use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    /// GPT-6.1 Sol, GPT-6 Astra and Sol, and GPT-5.6 Sol and Terra add this
    /// tier above `max`; both Luna models stop at `max`.
    ///
    /// Reachable natively (`alc codex`), but NOT through the bundled
    /// claude-codex bridge: that helper's own effort enum is
    /// `none|low|medium|high|xhigh|max`, so a request carrying `ultra`
    /// is refused. `cli::resolve_codex_defaults` clamps it at that one
    /// boundary, out loud, rather than letting the rejection surface as a
    /// confusing provider error mid-session.
    Ultra,
    /// GPT-6.3 Astra's long-running mode. Unlike the rungs below it, this is
    /// a mode of the Codex client rather than a depth the model is asked for:
    /// Codex adds persistent-mode instructions and a deadline it keeps
    /// renewing, and sends the Responses API an effort of `disabled`.
    ///
    /// So only native `alc codex` reaches it. Every bridged session is
    /// clamped to `max` at the same boundary as [`Self::Ultra`], out loud:
    /// the bridge has no agent loop to keep the work going.
    Persistent,
}

impl ReasoningEffort {
    pub const ALL: [Self; 7] = [
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
        Self::Ultra,
        Self::Persistent,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
            Self::Persistent => "persistent",
        }
    }
}

impl std::fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for ReasoningEffort {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" | "x-high" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            "ultra" => Ok(Self::Ultra),
            "persistent" => Ok(Self::Persistent),
            _ => bail!(
                "unknown reasoning effort '{value}'; expected low, medium, high, xhigh, max, ultra, or persistent"
            ),
        }
    }
}

/// How much of a model's window a session is given, on the Codex and
/// Antigravity kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextChoice {
    /// The window chatgpt.com advertises as the model's own (272K; 500K for
    /// GPT-6.1 Sol). Codex's own default too. On Antigravity, the family's
    /// standard window (`models/antigravity.json`).
    #[default]
    Standard,
    /// The model's `max_context_window` (872K today; the family's maximum on
    /// Antigravity). Past the standard window a turn uses plan limits
    /// faster, so this is opt-in.
    Max,
}

impl ContextChoice {
    pub const ALL: [Self; 2] = [Self::Standard, Self::Max];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Max => "max",
        }
    }

    pub fn is_standard(&self) -> bool {
        *self == Self::Standard
    }
}

impl std::fmt::Display for ContextChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for ContextChoice {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "standard" | "std" => Ok(Self::Standard),
            "max" | "maximum" => Ok(Self::Max),
            _ => bail!("unknown context choice '{value}'; expected standard or max"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Agent {
    Claude,
    Codex,
    Opencode,
    Pi,
    Copilot,
    Goose,
    Qwen,
    Kimi,
    /// Google's Antigravity CLI, which runs on its own Google login.
    Agy,
    /// Kilo CLI (`@kilocode/cli`), a fork of OpenCode.
    Kilo,
    /// Aider (`aider-chat`), a Python pair-programming CLI backed by LiteLLM.
    Aider,
    /// Google's Gemini CLI (`@google/gemini-cli`), speaking only the Gemini API.
    Gemini,
    /// Charm's Crush CLI.
    Crush,
    /// OpenHands CLI, with the session model supplied through LiteLLM.
    Openhands,
    /// Mistral Vibe.
    Vibe,
    /// Cline CLI.
    Cline,
    /// Hermes Agent by Nous Research.
    Hermes,
    /// Grok Build by xAI.
    Grok,
    /// JetBrains' Junie CLI.
    Junie,
}

impl Agent {
    pub const ALL: [Self; 19] = [
        Self::Claude,
        Self::Codex,
        Self::Opencode,
        Self::Pi,
        Self::Copilot,
        Self::Goose,
        Self::Qwen,
        Self::Kimi,
        Self::Agy,
        Self::Kilo,
        Self::Aider,
        Self::Gemini,
        Self::Crush,
        Self::Openhands,
        Self::Vibe,
        Self::Cline,
        Self::Hermes,
        Self::Grok,
        Self::Junie,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Copilot => "copilot",
            Self::Goose => "goose",
            Self::Qwen => "qwen",
            Self::Kimi => "kimi",
            Self::Agy => "agy",
            Self::Kilo => "kilo",
            Self::Aider => "aider",
            Self::Gemini => "gemini",
            Self::Crush => "crush",
            Self::Openhands => "openhands",
            Self::Vibe => "vibe",
            Self::Cline => "cline",
            Self::Hermes => "hermes",
            Self::Grok => "grok",
            Self::Junie => "junie",
        }
    }

    /// Built-in default provider profile when `[defaults]` has no entry.
    pub fn default_provider(self) -> &'static str {
        match self {
            Self::Claude | Self::Pi => "anthropic",
            Self::Codex => "codex",
            Self::Opencode
            | Self::Kilo
            | Self::Copilot
            | Self::Goose
            | Self::Aider
            | Self::Crush
            | Self::Openhands
            | Self::Vibe
            | Self::Cline
            | Self::Hermes
            | Self::Grok
            | Self::Junie => "openrouter",
            Self::Qwen | Self::Kimi => "openai",
            Self::Agy => "antigravity",
            Self::Gemini => "google",
        }
    }

    /// The vendor's page that says how to install this agent, as `agents.md`
    /// links it.
    pub fn install_page(self) -> &'static str {
        match self {
            Self::Claude => "https://code.claude.com/docs/en/setup",
            Self::Codex => "https://learn.chatgpt.com/docs/codex/cli",
            Self::Opencode => "https://opencode.ai/docs",
            Self::Pi => "https://github.com/earendil-works/pi",
            Self::Copilot => "https://docs.github.com/en/copilot/how-tos/copilot-cli",
            Self::Goose => "https://block.github.io/goose/",
            Self::Qwen => "https://github.com/QwenLM/qwen-code",
            Self::Kimi => "https://github.com/MoonshotAI/kimi-code",
            Self::Agy => "https://antigravity.google/docs/install/?tab=cli",
            Self::Kilo => "https://github.com/Kilo-Org/kilocode",
            Self::Aider => "https://aider.chat",
            Self::Gemini => "https://github.com/google-gemini/gemini-cli",
            Self::Crush => "https://github.com/charmbracelet/crush",
            Self::Openhands => "https://github.com/OpenHands/OpenHands-CLI",
            Self::Vibe => "https://github.com/mistralai/mistral-vibe",
            Self::Cline => "https://www.npmjs.com/package/cline",
            Self::Hermes => {
                "https://hermes-agent.nousresearch.com/docs/getting-started/installation"
            }
            Self::Grok => "https://x.ai/cli",
            Self::Junie => "https://github.com/JetBrains/junie",
        }
    }

    /// One-line protocol requirement used in compatibility errors.
    pub fn requirement(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code needs an Anthropic-compatible endpoint",
            Self::Codex => "Codex needs the OpenAI Responses API",
            Self::Opencode => "OpenCode needs an API-compatible provider",
            Self::Kilo => "Kilo needs an API-compatible provider",
            Self::Pi => "Pi needs an Anthropic-, OpenAI-, or OpenAI-compatible endpoint",
            Self::Copilot => "Copilot CLI needs an OpenAI- or Anthropic-compatible endpoint",
            Self::Goose => "Goose needs an OpenAI- or Anthropic-compatible endpoint",
            Self::Qwen => "Qwen Code needs an OpenAI-, Anthropic-, or Gemini-compatible endpoint",
            Self::Kimi => "Kimi Code CLI needs an OpenAI- or Anthropic-compatible endpoint",
            Self::Aider => "Aider needs an OpenAI- or Anthropic-compatible endpoint",
            Self::Gemini => "Gemini CLI speaks only the Gemini API, so it needs a google profile",
            Self::Crush => "Crush needs Chat Completions, Responses or Anthropic Messages",
            Self::Openhands => {
                "OpenHands CLI needs Chat Completions, Responses or Anthropic Messages"
            }
            Self::Vibe => "Mistral Vibe needs Chat Completions, Responses or Anthropic Messages",
            Self::Cline => "Cline CLI needs Chat Completions, Responses or Anthropic Messages",
            Self::Junie => {
                "Junie CLI does not support the Codex login through alc. Choose a profile with \
                 its own address for Chat Completions, Responses or Anthropic Messages"
            }
            Self::Grok => {
                "Grok Build would have to save the Codex bridge's per-session address in a \
                 shared config.toml. Choose a profile with its own address for Chat Completions, \
                 Responses or Anthropic Messages"
            }
            Self::Hermes => {
                "Hermes Agent's background process outlives the Codex bridge and keeps its \
                 per-session address and secret. Choose a profile with its own address for \
                 Chat Completions, Responses or Anthropic Messages"
            }
            Self::Agy => {
                "the Antigravity CLI needs its own Google login, or a Codex login or compatible \
                 API provider through alc's bridge"
            }
        }
    }
}

impl std::fmt::Display for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for Agent {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "opencode" | "open-code" => Ok(Self::Opencode),
            "pi" => Ok(Self::Pi),
            "copilot" | "copilot-cli" => Ok(Self::Copilot),
            "goose" => Ok(Self::Goose),
            "qwen" | "qwen-code" => Ok(Self::Qwen),
            "kimi" | "kimi-cli" | "kimi-code" => Ok(Self::Kimi),
            "agy" | "antigravity" | "antigravity-cli" => Ok(Self::Agy),
            "kilo" | "kilocode" | "kilo-code" => Ok(Self::Kilo),
            "aider" => Ok(Self::Aider),
            "gemini" | "gemini-cli" => Ok(Self::Gemini),
            "crush" => Ok(Self::Crush),
            "openhands" => Ok(Self::Openhands),
            "vibe" => Ok(Self::Vibe),
            "cline" => Ok(Self::Cline),
            "hermes" => Ok(Self::Hermes),
            "grok" => Ok(Self::Grok),
            "junie" => Ok(Self::Junie),
            _ => bail!(
                "unknown agent '{value}'; expected claude, codex, opencode, pi, copilot, goose, qwen, kimi, agy, kilo, aider, gemini, crush, openhands, vibe, cline, hermes, grok, or junie"
            ),
        }
    }
}

/// Why `agent` cannot run on the antigravity profile `name`, and what to do
/// instead.
///
/// alc 2.10 and earlier did run every agent there, by borrowing the OAuth
/// token agy stores and presenting itself to Google as agy. Antigravity's
/// terms name exactly that as a breach ("using third party software, tools,
/// or services to access the Service ... with Antigravity OAuth") and Google
/// suspends accounts for it, so the route is gone. What remains is running
/// the unmodified `agy` binary, which alc can still do on another agent's
/// behalf: as an MCP tool that runs `agy --print`.
pub fn agy_login_is_agy_only(name: &str, agent: Agent) -> String {
    let instead = if agent == Agent::Claude {
        "`alc claude --with-agy` (Claude Code on its own provider, with agy as a tool it can hand \
         tasks to)"
            .to_owned()
    } else {
        format!(
            "{agent} on another provider, with agy added as an MCP server: `alc mcp agy` (stdio)"
        )
    };
    format!(
        "provider '{name}' is agy's own Google login, which only the Antigravity CLI may use: \
         Antigravity's terms forbid other tools from signing in with it, and alc no longer routes \
         {agent} through it. Run agy itself with `alc agy`, or use {instead}"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    Anthropic,
    Openai,
    Openrouter,
    Codex,
    Ollama,
    Vllm,
    Llamacpp,
    Deepseek,
    Moonshot,
    Zai,
    Minimax,
    Groq,
    Xai,
    Google,
    Mistral,
    /// Alibaba Cloud Model Studio (DashScope), where the Qwen models are served.
    Alibaba,
    Cerebras,
    Together,
    Fireworks,
    Deepinfra,
    /// NVIDIA's hosted NIM endpoints (build.nvidia.com).
    Nvidia,
    /// Hugging Face Inference Providers, one router in front of many hosts.
    Huggingface,
    Sambanova,
    Custom,
    /// Google's Antigravity login, which the Antigravity CLI holds itself.
    Antigravity,
}

impl ProviderKind {
    pub const ALL: [Self; 25] = [
        Self::Anthropic,
        Self::Openai,
        Self::Openrouter,
        Self::Codex,
        Self::Ollama,
        Self::Vllm,
        Self::Llamacpp,
        Self::Deepseek,
        Self::Moonshot,
        Self::Zai,
        Self::Minimax,
        Self::Groq,
        Self::Xai,
        Self::Google,
        Self::Mistral,
        Self::Alibaba,
        Self::Cerebras,
        Self::Together,
        Self::Fireworks,
        Self::Deepinfra,
        Self::Nvidia,
        Self::Huggingface,
        Self::Sambanova,
        Self::Custom,
        Self::Antigravity,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Openrouter => "openrouter",
            Self::Codex => "codex",
            Self::Ollama => "ollama",
            Self::Vllm => "vllm",
            Self::Llamacpp => "llamacpp",
            Self::Deepseek => "deepseek",
            Self::Moonshot => "moonshot",
            Self::Zai => "zai",
            Self::Minimax => "minimax",
            Self::Groq => "groq",
            Self::Xai => "xai",
            Self::Google => "google",
            Self::Mistral => "mistral",
            Self::Alibaba => "alibaba",
            Self::Cerebras => "cerebras",
            Self::Together => "together",
            Self::Fireworks => "fireworks",
            Self::Deepinfra => "deepinfra",
            Self::Nvidia => "nvidia",
            Self::Huggingface => "huggingface",
            Self::Sambanova => "sambanova",
            Self::Custom => "custom",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn default_protocol(self) -> Protocol {
        match self {
            Self::Anthropic => Protocol::AnthropicMessages,
            Self::Openai | Self::Vllm => Protocol::OpenaiResponses,
            Self::Openrouter => Protocol::Dual,
            Self::Codex => Protocol::CodexNative,
            // llama-server answers all three: Chat Completions and Responses
            // under `/v1`, Anthropic Messages beside them.
            Self::Ollama | Self::Llamacpp => Protocol::Dual,
            Self::Deepseek
            | Self::Moonshot
            | Self::Zai
            | Self::Minimax
            | Self::Groq
            | Self::Xai
            | Self::Google
            | Self::Mistral
            | Self::Alibaba
            | Self::Cerebras
            | Self::Together
            | Self::Fireworks
            | Self::Deepinfra
            | Self::Nvidia
            | Self::Huggingface
            | Self::Sambanova => Protocol::OpenaiChat,
            Self::Custom => Protocol::OpenaiResponses,
            Self::Antigravity => Protocol::AntigravityNative,
        }
    }

    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("https://api.anthropic.com"),
            Self::Openai => Some("https://api.openai.com/v1"),
            Self::Openrouter => Some("https://openrouter.ai/api/v1"),
            Self::Ollama => Some("http://localhost:11434"),
            Self::Vllm => Some("http://localhost:8000/v1"),
            Self::Llamacpp => Some("http://localhost:8080/v1"),
            Self::Deepseek => Some("https://api.deepseek.com/v1"),
            Self::Moonshot => Some("https://api.moonshot.ai/v1"),
            Self::Zai => Some("https://api.z.ai/api/paas/v4"),
            Self::Minimax => Some("https://api.minimax.io/v1"),
            Self::Groq => Some("https://api.groq.com/openai/v1"),
            Self::Xai => Some("https://api.x.ai/v1"),
            Self::Google => Some("https://generativelanguage.googleapis.com/v1beta/openai"),
            Self::Mistral => Some("https://api.mistral.ai/v1"),
            // The Singapore (international) region. A key from the Beijing
            // region works only on `dashscope.aliyuncs.com`, and a workspace
            // can have an address of its own: both are a `base_url` away.
            Self::Alibaba => Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
            Self::Cerebras => Some("https://api.cerebras.ai/v1"),
            Self::Together => Some("https://api.together.ai/v1"),
            Self::Fireworks => Some("https://api.fireworks.ai/inference/v1"),
            Self::Deepinfra => Some("https://api.deepinfra.com/v1/openai"),
            Self::Nvidia => Some("https://integrate.api.nvidia.com/v1"),
            Self::Huggingface => Some("https://router.huggingface.co/v1"),
            Self::Sambanova => Some("https://api.sambanova.ai/v1"),
            Self::Codex | Self::Custom | Self::Antigravity => None,
        }
    }

    /// Separate Anthropic-compatible base URL for presets that proxy the
    /// Anthropic Messages API alongside their native OpenAI-chat endpoint.
    pub fn default_anthropic_base_url(self) -> Option<&'static str> {
        match self {
            Self::Deepseek => Some("https://api.deepseek.com/anthropic"),
            Self::Moonshot => Some("https://api.moonshot.ai/anthropic"),
            Self::Zai => Some("https://api.z.ai/api/anthropic"),
            Self::Minimax => Some("https://api.minimax.io/anthropic"),
            Self::Alibaba => Some("https://dashscope-intl.aliyuncs.com/apps/anthropic"),
            Self::Together => Some("https://api.together.ai"),
            Self::Fireworks => Some("https://api.fireworks.ai/inference"),
            Self::Deepinfra => Some("https://api.deepinfra.com/anthropic"),
            Self::Huggingface => Some("https://router.huggingface.co"),
            Self::Sambanova => Some("https://api.sambanova.ai"),
            // Mistral, Cerebras and NVIDIA document no Anthropic address.
            _ => None,
        }
    }

    pub fn default_key_env(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Openai => Some("OPENAI_API_KEY"),
            Self::Openrouter => Some("OPENROUTER_API_KEY"),
            Self::Deepseek => Some("DEEPSEEK_API_KEY"),
            Self::Moonshot => Some("MOONSHOT_API_KEY"),
            Self::Zai => Some("ZAI_API_KEY"),
            Self::Minimax => Some("MINIMAX_API_KEY"),
            Self::Groq => Some("GROQ_API_KEY"),
            Self::Xai => Some("XAI_API_KEY"),
            Self::Google => Some("GEMINI_API_KEY"),
            Self::Mistral => Some("MISTRAL_API_KEY"),
            Self::Alibaba => Some("DASHSCOPE_API_KEY"),
            Self::Cerebras => Some("CEREBRAS_API_KEY"),
            Self::Together => Some("TOGETHER_API_KEY"),
            Self::Fireworks => Some("FIREWORKS_API_KEY"),
            Self::Deepinfra => Some("DEEPINFRA_API_KEY"),
            Self::Nvidia => Some("NVIDIA_API_KEY"),
            Self::Huggingface => Some("HF_TOKEN"),
            Self::Sambanova => Some("SAMBANOVA_API_KEY"),
            // The variable llama-server itself reads `--api-key` from, so a
            // key exported for the server reaches the agents too.
            Self::Llamacpp => Some("LLAMA_API_KEY"),
            Self::Codex | Self::Ollama | Self::Vllm | Self::Custom | Self::Antigravity => None,
        }
    }

    /// The vendor's addresses beside the two defaults: another region of the
    /// same service. A profile on one of them is still on the vendor's server,
    /// and its key is that vendor's.
    fn regional_addresses(self) -> &'static [&'static str] {
        match self {
            // Model Studio's Beijing region. A key from there works only there.
            Self::Alibaba => &[
                "https://dashscope.aliyuncs.com/compatible-mode/v1",
                "https://dashscope.aliyuncs.com/apps/anthropic",
            ],
            _ => &[],
        }
    }

    /// Variables that name another address for the key in
    /// [`Self::default_key_env`]: the vendor's own, LiteLLM's and Goose's.
    fn address_envs(self) -> &'static [&'static str] {
        match self {
            Self::Anthropic => &["ANTHROPIC_BASE_URL", "ANTHROPIC_API_BASE", "ANTHROPIC_HOST"],
            Self::Openai => &["OPENAI_BASE_URL", "OPENAI_API_BASE", "OPENAI_HOST"],
            Self::Openrouter => &[
                "OPENROUTER_BASE_URL",
                "OPENROUTER_API_BASE",
                "OPENROUTER_HOST",
            ],
            Self::Google => &["GOOGLE_GEMINI_BASE_URL", "GEMINI_API_BASE"],
            _ => &[],
        }
    }

    /// A server someone runs for themselves: it serves only the models it
    /// loaded, answers a handful of requests at a time, and has no account to
    /// sign in to. Each of the three also answers Anthropic Messages at its
    /// root, beside the OpenAI routes under `/v1`, so Claude Code can drive it
    /// whichever OpenAI flavour the profile names for the other agents.
    pub fn is_local_server(self) -> bool {
        matches!(self, Self::Ollama | Self::Vllm | Self::Llamacpp)
    }
}

impl std::fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for ProviderKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "anthropic" => Ok(Self::Anthropic),
            "openai" | "open-ai" => Ok(Self::Openai),
            "openrouter" | "open-router" => Ok(Self::Openrouter),
            "codex" => Ok(Self::Codex),
            "ollama" => Ok(Self::Ollama),
            "vllm" | "v-llm" => Ok(Self::Vllm),
            "llamacpp" | "llama.cpp" | "llama-cpp" | "llama_cpp" | "llama-server" => {
                Ok(Self::Llamacpp)
            }
            "deepseek" => Ok(Self::Deepseek),
            "moonshot" | "moonshotai" => Ok(Self::Moonshot),
            "zai" | "z-ai" => Ok(Self::Zai),
            "minimax" => Ok(Self::Minimax),
            "groq" => Ok(Self::Groq),
            "xai" | "x-ai" | "grok" => Ok(Self::Xai),
            "google" | "gemini" => Ok(Self::Google),
            "mistral" | "mistralai" => Ok(Self::Mistral),
            "alibaba" | "dashscope" | "model-studio" | "bailian" => Ok(Self::Alibaba),
            "cerebras" => Ok(Self::Cerebras),
            "together" | "togetherai" | "together-ai" => Ok(Self::Together),
            "fireworks" | "fireworksai" | "fireworks-ai" => Ok(Self::Fireworks),
            "deepinfra" | "deep-infra" => Ok(Self::Deepinfra),
            "nvidia" | "nim" | "nvidia-nim" => Ok(Self::Nvidia),
            "huggingface" | "hugging-face" | "hf" => Ok(Self::Huggingface),
            "sambanova" | "samba-nova" => Ok(Self::Sambanova),
            "custom" => Ok(Self::Custom),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            _ => bail!(
                "unknown provider kind '{value}'; expected anthropic, openai, openrouter, codex, ollama, vllm, llamacpp, deepseek, moonshot, zai, minimax, groq, xai, google, mistral, alibaba, cerebras, together, fireworks, deepinfra, nvidia, huggingface, sambanova, custom, or antigravity"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    AnthropicMessages,
    OpenaiResponses,
    OpenaiChat,
    CodexNative,
    Dual,
    /// The Antigravity CLI talking to Google with its own login; meaningful
    /// only on the antigravity kind.
    AntigravityNative,
}

impl Protocol {
    pub const ALL: [Self; 6] = [
        Self::AnthropicMessages,
        Self::OpenaiResponses,
        Self::OpenaiChat,
        Self::CodexNative,
        Self::Dual,
        Self::AntigravityNative,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic-messages",
            Self::OpenaiResponses => "openai-responses",
            Self::OpenaiChat => "openai-chat",
            Self::CodexNative => "codex-native",
            Self::Dual => "dual",
            Self::AntigravityNative => "antigravity-native",
        }
    }

    pub fn supports_anthropic(self) -> bool {
        matches!(self, Self::AnthropicMessages | Self::Dual)
    }

    pub fn supports_responses(self) -> bool {
        matches!(self, Self::OpenaiResponses | Self::Dual)
    }
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for Protocol {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "anthropic" | "anthropic-messages" | "messages" => Ok(Self::AnthropicMessages),
            "openai" | "openai-responses" | "responses" => Ok(Self::OpenaiResponses),
            "openai-chat" | "chat" | "chat-completions" => Ok(Self::OpenaiChat),
            "codex" | "codex-native" | "native" => Ok(Self::CodexNative),
            "dual" | "both" => Ok(Self::Dual),
            "antigravity" | "antigravity-native" => Ok(Self::AntigravityNative),
            _ => bail!(
                "unknown protocol '{value}'; expected anthropic-messages, openai-responses, openai-chat, codex-native, dual, or antigravity-native"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthStyle {
    ApiKey,
    Bearer,
    Native,
    None,
}

impl AuthStyle {
    pub const ALL: [Self; 4] = [Self::ApiKey, Self::Bearer, Self::Native, Self::None];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::Bearer => "bearer",
            Self::Native => "native",
            Self::None => "none",
        }
    }
}

impl std::fmt::Display for AuthStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for AuthStyle {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "api-key" | "apikey" | "key" => Ok(Self::ApiKey),
            "bearer" | "token" => Ok(Self::Bearer),
            "native" => Ok(Self::Native),
            "none" | "no-auth" => Ok(Self::None),
            _ => bail!("unknown auth style '{value}'; expected api-key, bearer, native, or none"),
        }
    }
}

/// The wire alc's bridge speaks to a provider for an agent that cannot speak
/// it itself ([`Provider::bridge_wire`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiWire {
    Responses,
    Chat,
    Messages,
}

impl ApiWire {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Responses => "OpenAI Responses",
            Self::Chat => "OpenAI Chat Completions",
            Self::Messages => "Anthropic Messages",
        }
    }
}

/// Where the bridge sends a translated turn: the provider's own endpoint for
/// [`ApiEndpoint::wire`], and the key it signs with.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiEndpoint {
    pub kind: ProviderKind,
    pub wire: ApiWire,
    /// The full request URL: `…/responses`, `…/chat/completions` or
    /// `…/v1/messages`.
    pub url: String,
    pub auth: AuthStyle,
    pub key: Option<String>,
}

impl std::fmt::Debug for ApiEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiEndpoint")
            .field("kind", &self.kind)
            .field("wire", &self.wire)
            .field("url", &self.url)
            .field("auth", &self.auth)
            .field("key", &self.key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Provider {
    pub kind: ProviderKind,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Whether a Codex session gets the model's standard window or its
    /// maximum. Only a codex profile may leave the standard default.
    #[serde(default, skip_serializing_if = "ContextChoice::is_standard")]
    pub context: ContextChoice,
    pub small_model: Option<String>,
    pub base_url: Option<String>,
    pub anthropic_base_url: Option<String>,
    pub protocol: Protocol,
    pub auth: AuthStyle,
    pub api_key_env: Option<String>,
    pub codex_profile: Option<String>,
    /// The Codex home holding this profile's login (`auth.json`, `config.toml`).
    ///
    /// Absolute. `None` leaves the choice to the environment (`CODEX_HOME`,
    /// then `~/.codex`), which is what every profile did before this field
    /// existed. Setting it is how a second ChatGPT login becomes a second
    /// profile: `alc usage` reads that account's quota and a launch through
    /// this profile exports the same home, so the account you see is the one
    /// you use.
    pub codex_home: Option<String>,
    /// The Claude Code config directory holding this profile's login.
    ///
    /// Absolute, and the same idea as [`Provider::codex_home`] for an
    /// Anthropic profile that runs on Claude Code's own login rather than an
    /// API key.
    pub claude_config_dir: Option<String>,
    pub enabled: bool,
    /// Profiles that answer a bridged turn this one refuses for quota, in the
    /// order they are tried (`crate::bridge::failover`).
    ///
    /// Opt-in and empty by default, which is the whole safety argument: a
    /// profile that names none is served exactly as before. Only this
    /// profile's own list is read when it is the one launched; a fallback's
    /// list is not followed, so a chain is spelled out in full where it is
    /// meant. Written after every other field, and only when non-empty, so a
    /// config that never used it saves byte for byte as it always did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback: Vec<String>,
}

impl Default for Provider {
    fn default() -> Self {
        Self::for_kind(ProviderKind::Custom)
    }
}

impl Provider {
    pub fn for_kind(kind: ProviderKind) -> Self {
        let model = match kind {
            ProviderKind::Anthropic => "sonnet",
            ProviderKind::Openai => "gpt-6.2-sol",
            ProviderKind::Openrouter => "anthropic/claude-sonnet-5.6",
            ProviderKind::Codex => "",
            ProviderKind::Ollama => "qwen3-coder",
            ProviderKind::Deepseek => "deepseek-v4-pro",
            ProviderKind::Moonshot => "kimi-k3.1-pro",
            ProviderKind::Zai => "glm-5.4",
            ProviderKind::Minimax => "MiniMax-M4",
            ProviderKind::Groq => "openai/gpt-oss-120b",
            ProviderKind::Xai => "grok-4.7",
            ProviderKind::Google => "gemini-3.8-flash",
            ProviderKind::Mistral => "mistral-large-4-0",
            ProviderKind::Alibaba => "qwen4-max",
            ProviderKind::Cerebras => "gpt-oss-120b",
            ProviderKind::Together => "moonshotai/Kimi-K3.1-Pro",
            ProviderKind::Fireworks => "accounts/fireworks/models/kimi-k3p1-pro",
            ProviderKind::Deepinfra => "moonshotai/Kimi-K3.1-Pro",
            ProviderKind::Nvidia => "nvidia/nemotron-3-ultra-550b-a55b",
            ProviderKind::Huggingface => "zai-org/GLM-5.3",
            ProviderKind::Sambanova => "MiniMax-M3.1-Flash",
            ProviderKind::Antigravity => "claude-opus-5-5-high",
            ProviderKind::Vllm | ProviderKind::Llamacpp | ProviderKind::Custom => "",
        };
        let auth = match kind {
            ProviderKind::Anthropic => AuthStyle::ApiKey,
            ProviderKind::Openai
            | ProviderKind::Openrouter
            | ProviderKind::Deepseek
            | ProviderKind::Moonshot
            | ProviderKind::Zai
            | ProviderKind::Minimax
            | ProviderKind::Groq
            | ProviderKind::Xai
            | ProviderKind::Google
            | ProviderKind::Mistral
            | ProviderKind::Alibaba
            | ProviderKind::Cerebras
            | ProviderKind::Together
            | ProviderKind::Fireworks
            | ProviderKind::Deepinfra
            | ProviderKind::Nvidia
            | ProviderKind::Huggingface
            | ProviderKind::Sambanova => AuthStyle::Bearer,
            ProviderKind::Codex | ProviderKind::Antigravity => AuthStyle::Native,
            ProviderKind::Ollama
            | ProviderKind::Vllm
            | ProviderKind::Llamacpp
            | ProviderKind::Custom => AuthStyle::None,
        };
        Self {
            kind,
            model: model.to_owned(),
            reasoning_effort: (kind == ProviderKind::Openai).then_some(ReasoningEffort::Low),
            context: ContextChoice::Standard,
            small_model: (kind == ProviderKind::Deepseek).then(|| "deepseek-flash".to_owned()),
            base_url: kind.default_base_url().map(str::to_owned),
            anthropic_base_url: kind.default_anthropic_base_url().map(str::to_owned),
            protocol: kind.default_protocol(),
            auth,
            api_key_env: kind.default_key_env().map(str::to_owned),
            codex_profile: None,
            codex_home: None,
            claude_config_dir: None,
            enabled: true,
            fallback: Vec::new(),
        }
    }

    /// The account directory this profile pins, if it pins one.
    ///
    /// Empty strings read as unset so `alc config upsert --codex-home ''`
    /// clears the field the same way the other optional strings clear.
    pub fn pinned_codex_home(&self) -> Option<&str> {
        self.codex_home.as_deref().filter(|value| !value.is_empty())
    }

    /// See [`Provider::pinned_codex_home`].
    pub fn pinned_claude_config_dir(&self) -> Option<&str> {
        self.claude_config_dir
            .as_deref()
            .filter(|value| !value.is_empty())
    }

    /// Refuses an account directory that names the wrong kind of login, or
    /// that is relative.
    ///
    /// A relative path would resolve against whichever directory the launch
    /// happened to start in, and a Codex home on an Anthropic profile would
    /// silently never be read — both fail later, somewhere less obvious.
    pub fn validate_account_dirs(&self, name: &str) -> Result<()> {
        for (value, field, kind) in [
            (self.pinned_codex_home(), "codex_home", ProviderKind::Codex),
            (
                self.pinned_claude_config_dir(),
                "claude_config_dir",
                ProviderKind::Anthropic,
            ),
        ] {
            let Some(value) = value else { continue };
            if self.kind != kind {
                bail!("provider '{name}' sets {field} but is not a {kind} profile");
            }
            if !Path::new(value).is_absolute() {
                bail!("provider '{name}' {field} must be an absolute path");
            }
        }
        Ok(())
    }

    /// Refuses an address no agent can use. Agents add a path to its end, so
    /// anything after a `?` swallows that path. The message leaves the address
    /// out: it can hold a key.
    pub fn validate_addresses(&self, name: &str) -> Result<()> {
        for (field, value) in [
            ("base_url", &self.base_url),
            ("anthropic_base_url", &self.anthropic_base_url),
        ] {
            let Some(value) = value.as_deref().filter(|value| !value.is_empty()) else {
                continue;
            };
            let url = reqwest::Url::parse(value)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                .filter(|_| !value.contains(char::is_whitespace));
            let Some(url) = url else {
                bail!(
                    "provider '{name}' {field} must be a full address without spaces, such as https://gateway.example/v1"
                );
            };
            if url.query().is_some() || url.fragment().is_some() {
                bail!(
                    "provider '{name}' {field} has a '?' or '#' part; agents add a path to the end \
                     of the address, so leave that part out (Azure OpenAI: \
                     https://<resource>.openai.azure.com/openai/v1)"
                );
            }
        }
        Ok(())
    }

    /// The main address. A gateway that offers only the Anthropic API has one
    /// address, whichever of the two fields it was written in.
    pub fn effective_base_url(&self) -> Option<&str> {
        let anthropic_only =
            self.kind == ProviderKind::Custom && self.protocol == Protocol::AnthropicMessages;
        [
            self.base_url.as_deref(),
            self.anthropic_base_url
                .as_deref()
                .filter(|_| anthropic_only),
        ]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
    }

    /// Whether every address the profile names is on the vendor's own servers,
    /// whatever its path.
    ///
    /// The key of a moved profile is for the new address. What goes to the
    /// vendor by itself may use the profile only while this holds: an agent's
    /// built-in entry for that vendor, or a question about the quota.
    pub fn at_vendor_address(&self) -> bool {
        [
            self.effective_base_url(),
            self.anthropic_base_url.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|url| !url.is_empty())
        .all(|url| self.is_on_vendor_server(url))
    }

    /// A shell set up for a gateway, when this profile would take the
    /// gateway's key to the vendor.
    ///
    /// A company sets key and address together, and the vendor's own tools
    /// read both. alc reads only the key; the address is the profile's. An
    /// address on this machine does not count: it is often a proxy that passes
    /// the vendor's key on, or alc's own observer for `--metrics`.
    pub fn shell_gateway(&self, var: impl Fn(&str) -> Option<String>) -> Option<ShellGateway> {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let key = self.kind.default_key_env()?;
        if self.api_key_env.as_deref() != Some(key) || var(key).is_none() {
            return None;
        }
        let (address, host, vendor) = self.foreign_address(self.kind.address_envs(), var)?;
        Some(ShellGateway {
            key,
            address,
            host,
            vendor,
        })
    }

    /// The first of `names` that points to a server other than this profile's,
    /// which is the vendor's: the variable and both host names.
    fn foreign_address(
        &self,
        names: &[&'static str],
        var: impl Fn(&str) -> Option<String>,
    ) -> Option<(&'static str, String, String)> {
        let messages =
            self.kind == ProviderKind::Anthropic || self.protocol == Protocol::AnthropicMessages;
        let vendor = match messages {
            true => self.effective_anthropic_base_url(),
            false => self.effective_base_url(),
        }
        .filter(|url| !url.is_empty())
        .or(self.kind.default_base_url())
        .filter(|url| self.is_on_vendor_server(url))?;
        let (address, url) = names.iter().find_map(|name| {
            let url = var(name).filter(|url| {
                !url.is_empty()
                    && !self.is_on_vendor_server(url)
                    && !crate::network::loopback_address(url)
            })?;
            Some((*name, url))
        })?;
        // Either address may hold a password.
        let host = |url: &str| Some(reqwest::Url::parse(url).ok()?.host_str()?.to_owned());
        let gateway = host(&url).unwrap_or_else(|| "another server".to_owned());
        Some((address, gateway, host(vendor)?))
    }

    /// The problem and the command against it, when Claude Code would use its
    /// own login at Anthropic in a shell that sends it to a gateway.
    ///
    /// Only a note: a session of alc on another profile has such an address in
    /// its environment too, with an empty token, and may start this one.
    pub fn login_past_gateway(
        &self,
        name: &str,
        var: impl Fn(&str) -> Option<String>,
    ) -> Option<(String, String)> {
        const TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
        let token = var(TOKEN);
        if self.auth == AuthStyle::Native
            || token.as_deref() == Some("")
            || self.shell_gateway(&var).is_some()
        {
            return None;
        }
        let (address, host, vendor) = self.foreign_address(&["ANTHROPIC_BASE_URL"], var)?;
        let key = match token {
            Some(_) => format!(" --auth bearer --api-key-env {TOKEN}"),
            None => String::new(),
        };
        Some((
            format!(
                "{address} points to {host}, but profile '{name}' uses Claude Code's login at {vendor}"
            ),
            format!(
                "alc config upsert {name} {} \"${address}\"{key}",
                self.address_option()
            ),
        ))
    }

    /// Header variables of the shell that are for another server than this
    /// profile's. Many agents' SDKs send them wherever the agent is pointed,
    /// and a gateway's often hold a credential.
    ///
    /// They are for the address the shell names beside them, else for their own
    /// vendor. On a custom or moved profile they may well be for its gateway.
    pub fn foreign_headers(&self, var: impl Fn(&str) -> Option<String>) -> Vec<&'static str> {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let ours = [
            self.effective_base_url(),
            self.effective_anthropic_base_url(),
        ];
        let vendor = self.kind != ProviderKind::Custom && self.at_vendor_address();
        [
            (
                ProviderKind::Anthropic,
                ["ANTHROPIC_BASE_URL", "ANTHROPIC_API_BASE"],
                &["ANTHROPIC_CUSTOM_HEADERS"][..],
            ),
            (
                ProviderKind::Openai,
                ["OPENAI_BASE_URL", "OPENAI_API_BASE"],
                &[
                    "OPENAI_CUSTOM_HEADERS",
                    "OPENAI_ORGANIZATION",
                    "OPENAI_ORG_ID",
                    "OPENAI_PROJECT",
                    "OPENAI_PROJECT_ID",
                ],
            ),
            (
                ProviderKind::Google,
                ["GOOGLE_GEMINI_BASE_URL", "GEMINI_API_BASE"],
                &["GEMINI_CLI_CUSTOM_HEADERS"],
            ),
        ]
        .into_iter()
        .filter(
            |(kind, addresses, _)| match addresses.iter().find_map(|name| var(name)) {
                Some(url) => !ours.iter().flatten().any(|our| same_server(our, &url)),
                None => vendor && self.kind != *kind,
            },
        )
        .flat_map(|(_, _, names)| names.iter().copied())
        .filter(|name| var(name).is_some())
        .collect()
    }

    /// The shell's gateway for Claude Code, when an agent that finds its token
    /// would send it along with the profile's own key.
    ///
    /// Anthropic's SDK takes `ANTHROPIC_AUTH_TOKEN` by itself and sends it to
    /// the address the agent names: Crush up to 1.2.1 at least, and Pi 0.74.2.
    /// The three go together. A `claude` that the agent starts would pair what
    /// is left of them with something else.
    pub fn unwanted_gateway(
        &self,
        has_key: bool,
        var: impl Fn(&str) -> Option<String>,
    ) -> &'static [&'static str] {
        const TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
        let set = var(TOKEN).is_some_and(|token| !token.is_empty());
        if !set
            || self.api_key_env.as_deref() == Some(TOKEN)
            || self.api_wire() != Some(ApiWire::Messages)
        {
            return &[];
        }
        // Without a key Pi signs in to Anthropic with a login of its own, and
        // a token without an address may be for there.
        let login = !has_key && self.kind == ProviderKind::Anthropic && self.at_vendor_address();
        if login && self.foreign_address(&["ANTHROPIC_BASE_URL"], var).is_none() {
            return &[];
        }
        &[TOKEN, "ANTHROPIC_BASE_URL", "ANTHROPIC_API_KEY"]
    }

    /// The key in the profile's variable, unless the shell has it for another
    /// address.
    pub fn shell_key(&self) -> Option<String> {
        let key = shell(self.api_key_env.as_deref()?).filter(|value| !value.is_empty())?;
        self.shell_gateway(shell).is_none().then_some(key)
    }

    /// The option for the address that [`Self::foreign_address`] compares.
    fn address_option(&self) -> &'static str {
        match (self.kind, self.anthropic_base_url.as_deref()) {
            (ProviderKind::Anthropic, Some(url)) if !url.is_empty() => "--anthropic-base-url",
            _ => "--base-url",
        }
    }

    /// The command that gives the profile the gateway's address.
    pub fn adopt(&self, name: &str, gateway: &ShellGateway) -> String {
        let option = self.address_option();
        let value = match gateway.address {
            // Without the path that alc needs, or of Google's own API.
            "OPENAI_HOST" | "OPENROUTER_HOST" | "GOOGLE_GEMINI_BASE_URL" | "GEMINI_API_BASE" => {
                "<its OpenAI-compatible address>".to_owned()
            }
            address => format!("\"${address}\""),
        };
        format!("alc config upsert {name} {option} {value}")
    }

    pub(crate) fn is_on_vendor_server(&self, url: &str) -> bool {
        [
            self.kind.default_base_url(),
            self.kind.default_anthropic_base_url(),
        ]
        .into_iter()
        .flatten()
        .chain(self.kind.regional_addresses().iter().copied())
        .any(|vendor| same_server(vendor, url))
    }

    /// The separate Anthropic address, when it belongs with the main one.
    ///
    /// Ten presets come with both. Moving such a profile to a gateway with
    /// `base_url` leaves the preset's other address behind, and the gateway's
    /// key would go to the vendor with every Claude Code request. The same
    /// holds for the vendor's other region, set as its documentation says.
    pub(crate) fn own_anthropic_base_url(&self) -> Option<&str> {
        let url = self
            .anthropic_base_url
            .as_deref()
            .filter(|url| !url.is_empty())?;
        // One of the vendor's own Anthropic addresses, in any region. It takes
        // the key of the main address on the same server and no other: a key
        // from one region is refused in the next, and a gateway's key is not
        // the vendor's at all.
        let preset =
            self.kind.default_anthropic_base_url().is_some() && self.is_on_vendor_server(url);
        let moved = self
            .effective_base_url()
            .is_some_and(|main| !same_server(main, url));
        (!(preset && moved)).then_some(url)
    }

    /// Why a custom profile cannot be used yet, when it has no main address.
    pub fn missing_base_url(&self) -> Option<&'static str> {
        if self.kind != ProviderKind::Custom || self.effective_base_url().is_some() {
            return None;
        }
        let anthropic = self.anthropic_base_url.as_deref();
        Some(if anthropic.is_some_and(|url| !url.is_empty()) {
            "needs a base_url; if the server offers only the Anthropic API, set protocol to anthropic-messages"
        } else {
            "needs a base_url"
        })
    }

    /// The root of the Anthropic API: every client appends `/v1/messages` to it.
    ///
    /// Gateways often document the address with `/v1`, and an OpenAI-style base
    /// URL ends in it. Six agents then asked for `/v1/v1/messages`, so it is
    /// dropped here, together with trailing slashes.
    pub fn effective_anthropic_base_url(&self) -> Option<&str> {
        let url = self.own_anthropic_base_url().or_else(|| {
            if self.protocol.supports_anthropic() || self.kind.is_local_server() {
                self.effective_base_url()
            } else {
                None
            }
        })?;
        let url = url.trim_end_matches('/');
        Some(url.strip_suffix("/v1").unwrap_or(url).trim_end_matches('/'))
    }

    pub fn speaks_anthropic(&self) -> bool {
        self.protocol.supports_anthropic()
            || self.kind.is_local_server()
            || self.own_anthropic_base_url().is_some()
    }

    pub fn speaks_responses(&self) -> bool {
        self.protocol.supports_responses()
    }

    /// Documented assumption: every known Responses endpoint also serves
    /// Chat Completions (OpenAI, OpenRouter, vLLM, the bundled bridge).
    pub fn speaks_chat(&self) -> bool {
        matches!(
            self.protocol,
            Protocol::OpenaiChat | Protocol::OpenaiResponses | Protocol::Dual
        )
    }

    pub fn supports(&self, agent: Agent) -> bool {
        self.supports_natively(agent) || self.bridge_wire(agent).is_some()
    }

    /// Whether `agent` reaches this profile without alc translating: on its
    /// own wire, or (Codex and Antigravity) through the bridge that exists
    /// for that login.
    pub fn supports_natively(&self, agent: Agent) -> bool {
        if !self.enabled {
            return false;
        }
        if self.kind == ProviderKind::Antigravity {
            // agy's Google login is agy's alone: Antigravity's terms forbid
            // other tools from using it, so no other agent is routed through
            // it. They can still hand work to agy itself (`alc mcp agy`).
            return agent == Agent::Agy;
        }
        if agent == Agent::Agy {
            // agy reaches the Codex login through the bridge's Code Assist
            // surface (`bridge::code_assist`).
            return self.kind == ProviderKind::Codex;
        }
        if agent == Agent::Gemini {
            // Gemini CLI speaks only the Gemini API, never Codex or OpenAI/Anthropic.
            return self.kind == ProviderKind::Google;
        }
        if self.protocol == Protocol::AntigravityNative {
            // antigravity-native is only meaningful on the antigravity kind.
            return false;
        }
        if self.kind == ProviderKind::Codex {
            // The session address cannot persist in a gateway or a shared file.
            return !matches!(agent, Agent::Hermes | Agent::Grok | Agent::Junie);
        }
        if self.protocol == Protocol::CodexNative {
            // codex-native is only meaningful on the codex kind.
            return false;
        }
        match agent {
            Agent::Claude => self.speaks_anthropic(),
            Agent::Codex => self.kind == ProviderKind::Ollama || self.speaks_responses(),
            Agent::Opencode | Agent::Kilo => true,
            Agent::Pi
            | Agent::Kimi
            | Agent::Crush
            | Agent::Openhands
            | Agent::Vibe
            | Agent::Cline
            | Agent::Hermes
            | Agent::Grok
            | Agent::Junie => {
                self.speaks_chat() || self.speaks_responses() || self.speaks_anthropic()
            }
            Agent::Copilot | Agent::Goose | Agent::Qwen | Agent::Aider => {
                self.speaks_chat() || self.speaks_anthropic()
            }
            // Answered above.
            Agent::Agy | Agent::Gemini => false,
        }
    }

    /// The wire alc's in-process bridge speaks to this profile for an agent
    /// that cannot reach it itself, or `None` when the agent needs no
    /// translation or the profile offers nothing to translate to. Responses
    /// where the profile says that is its API; Chat Completions where it
    /// offers both, as the surface every dual server implements most fully;
    /// Messages last.
    pub fn bridge_wire(&self, agent: Agent) -> Option<ApiWire> {
        if !self.enabled
            || matches!(self.kind, ProviderKind::Codex | ProviderKind::Antigravity)
            || matches!(
                self.protocol,
                Protocol::CodexNative | Protocol::AntigravityNative
            )
            || !matches!(agent, Agent::Claude | Agent::Codex | Agent::Agy)
            || self.supports_natively(agent)
        {
            return None;
        }
        self.api_wire()
    }

    /// The wire alc's bridge would speak to this profile's own API, whichever
    /// agent is asking: the preference [`Provider::bridge_wire`] applies once
    /// it has decided the agent needs a translation at all. A fallback is
    /// always reached through the bridge, so this is the question a fallback
    /// is asked. `None` for a login rather than an API (Codex, Antigravity)
    /// and for a profile that offers nothing the bridge speaks.
    pub fn api_wire(&self) -> Option<ApiWire> {
        if matches!(self.kind, ProviderKind::Codex | ProviderKind::Antigravity)
            || matches!(
                self.protocol,
                Protocol::CodexNative | Protocol::AntigravityNative
            )
        {
            return None;
        }
        let openai = self.effective_base_url().is_some();
        if openai && self.protocol == Protocol::OpenaiResponses {
            Some(ApiWire::Responses)
        } else if openai && self.speaks_chat() {
            Some(ApiWire::Chat)
        } else if self.speaks_anthropic() && self.effective_anthropic_base_url().is_some() {
            Some(ApiWire::Messages)
        } else {
            None
        }
    }
}

/// Variables that belong to a gateway, and the servers involved.
#[derive(Debug, PartialEq)]
pub struct ShellGateway {
    pub key: &'static str,
    pub address: &'static str,
    /// The gateway's host name.
    host: String,
    /// Where the profile would take the key instead.
    vendor: String,
}

fn shell(name: &str) -> Option<String> {
    env::var(name).ok()
}

/// Whether two addresses share scheme, host and port.
pub(crate) fn same_server(a: &str, b: &str) -> bool {
    let origin = |url| reqwest::Url::parse(url).ok().map(|url| url.origin());
    origin(a).is_some_and(|a| Some(a) == origin(b))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Defaults(BTreeMap<Agent, String>);

impl Default for Defaults {
    /// Empty: a fresh config names no default explicitly, so every agent
    /// resolves through `get`'s `Agent::default_provider()` fallback and
    /// `is_explicit` stays `false` until something actually writes a key
    /// (`config set-default`, the TUI, or an older alc's saved config.toml).
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl Defaults {
    pub fn get(&self, agent: Agent) -> &str {
        self.0
            .get(&agent)
            .map(String::as_str)
            .unwrap_or_else(|| agent.default_provider())
    }

    pub fn set(&mut self, agent: Agent, provider: impl Into<String>) {
        self.0.insert(agent, provider.into());
    }

    /// Whether the config file names this default itself (vs. built-in fallback).
    pub fn is_explicit(&self, agent: Agent) -> bool {
        self.0.contains_key(&agent)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub defaults: Defaults,
    pub providers: BTreeMap<String, Provider>,
}

impl Default for Config {
    fn default() -> Self {
        let mut providers: BTreeMap<String, Provider> = [
            ("anthropic", ProviderKind::Anthropic),
            ("openai", ProviderKind::Openai),
            ("openrouter", ProviderKind::Openrouter),
            ("codex", ProviderKind::Codex),
            ("ollama", ProviderKind::Ollama),
            ("vllm", ProviderKind::Vllm),
            ("antigravity", ProviderKind::Antigravity),
        ]
        .into_iter()
        .map(|(name, kind)| (name.to_owned(), Provider::for_kind(kind)))
        .collect();
        // vLLM model IDs are deployment-specific, so keep the starter profile as a template.
        if let Some(vllm) = providers.get_mut("vllm") {
            vllm.enabled = false;
        }

        Self {
            version: CONFIG_VERSION,
            defaults: Defaults::default(),
            providers,
        }
    }
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        if self.version != CONFIG_VERSION {
            bail!(
                "unsupported config version {}; this alc supports version {CONFIG_VERSION}",
                self.version
            );
        }
        if self.providers.is_empty() {
            bail!("at least one provider profile is required");
        }
        for (name, provider) in &self.providers {
            validate_profile_name(name)?;
            if !provider.enabled {
                continue;
            }
            if provider.kind != ProviderKind::Codex && provider.model.trim().is_empty() {
                bail!("provider '{name}' needs a model");
            }
            if let Some(problem) = provider.missing_base_url() {
                bail!("custom provider '{name}' {problem}");
            }
            if provider.context != ContextChoice::Standard
                && !matches!(
                    provider.kind,
                    ProviderKind::Codex | ProviderKind::Antigravity
                )
            {
                bail!(
                    "provider '{name}' sets context = \"{}\", which only a codex or antigravity profile can use",
                    provider.context
                );
            }
            provider.validate_account_dirs(name)?;
            provider.validate_addresses(name)?;
        }
        self.validate_fallbacks()?;
        for agent in Agent::ALL {
            let default_name = self.defaults.get(agent);
            match self.providers.get(default_name) {
                Some(provider) if provider.supports(agent) => {}
                // Saved by an alc that still routed other agents through agy's
                // login. Not a reason to refuse the whole file: the launch
                // that would use it says why it no longer can.
                Some(provider) if provider.kind == ProviderKind::Antigravity => {}
                Some(provider) if self.defaults.is_explicit(agent) => bail!(
                    "provider '{default_name}' ({}) cannot be used with {agent}; {}",
                    provider.kind,
                    agent.requirement(),
                ),
                None if self.defaults.is_explicit(agent) => {
                    bail!("default {agent} provider '{default_name}' does not exist")
                }
                // Implicit fallback that is absent or incompatible: only an error
                // once the user actually launches that agent (resolve reports it).
                _ => {}
            }
        }
        Ok(())
    }

    /// Refuses a `fallback` list the bridge could not follow.
    ///
    /// Checked for every profile, turned off or not: the names are structure,
    /// and a list that points nowhere is a mistake whichever profile is on
    /// today. A turned-off fallback is not an error here - it is skipped when
    /// a turn needs it, so turning a profile off never invalidates the file.
    ///
    /// Cycles are refused although only the launched profile's own list is
    /// ever followed: `a` naming `b` while `b` names `a` reads as a chain,
    /// and refusing it now keeps the meaning of today's configs unchanged if
    /// lists are ever followed further.
    fn validate_fallbacks(&self) -> Result<()> {
        for (name, provider) in &self.providers {
            for (position, fallback) in provider.fallback.iter().enumerate() {
                if fallback == name {
                    bail!(
                        "provider '{name}' lists itself as a fallback; remove it from `fallback`"
                    );
                }
                if provider.fallback[..position].contains(fallback) {
                    bail!("provider '{name}' lists fallback '{fallback}' twice");
                }
                let Some(target) = self.providers.get(fallback) else {
                    bail!(
                        "provider '{name}' falls back to '{fallback}', which does not exist; run `alc config` to see the profiles"
                    );
                };
                if target.kind == ProviderKind::Antigravity {
                    bail!(
                        "provider '{name}' falls back to '{fallback}', but agy's login is agy's alone and alc's bridge does not use it"
                    );
                }
                if target.kind != ProviderKind::Codex && target.api_wire().is_none() {
                    bail!(
                        "provider '{name}' falls back to '{fallback}' ({}), which alc's bridge cannot serve; a fallback must be a codex profile or speak OpenAI Responses, Chat Completions or Anthropic Messages",
                        target.kind
                    );
                }
            }
        }
        for start in self.providers.keys() {
            let mut path = vec![start.as_str()];
            self.refuse_cycle(&mut path)?;
        }
        Ok(())
    }

    fn refuse_cycle<'a>(&'a self, path: &mut Vec<&'a str>) -> Result<()> {
        let Some(last) = path.last().copied() else {
            return Ok(());
        };
        let Some(provider) = self.providers.get(last) else {
            return Ok(());
        };
        for next in &provider.fallback {
            if path.contains(&next.as_str()) {
                path.push(next);
                bail!("provider fallbacks form a cycle: {}", path.join(" -> "));
            }
            path.push(next);
            self.refuse_cycle(path)?;
            path.pop();
        }
        Ok(())
    }

    pub fn resolve<'a>(
        &'a self,
        agent: Agent,
        requested: Option<&str>,
    ) -> Result<(&'a str, &'a Provider)> {
        let requested = requested.unwrap_or_else(|| self.defaults.get(agent));
        if let Some((name, provider)) = self.providers.get_key_value(requested) {
            // Said before compatibility: a disabled profile supports nothing,
            // and blaming its protocol - the starter vLLM template's, say -
            // sends someone looking for a problem it does not have.
            if !provider.enabled {
                let model = if provider.model.trim().is_empty() {
                    " --model <id>"
                } else {
                    ""
                };
                bail!(
                    "provider '{name}' is turned off; turn it on with `alc config upsert {name} --enable{model}`"
                );
            }
            if provider.kind == ProviderKind::Antigravity && agent != Agent::Agy {
                bail!("{}", agy_login_is_agy_only(name, agent));
            }
            if !provider.supports(agent) {
                bail!(
                    "provider '{name}' ({}) is not compatible with {agent}; {}. Run `alc doctor` for the compatibility matrix",
                    provider.kind,
                    agent.requirement()
                );
            }
            return Ok((name.as_str(), provider));
        }

        let kind = requested.parse::<ProviderKind>().ok();
        let matches: Vec<_> = self
            .providers
            .iter()
            .filter(|(_, provider)| kind == Some(provider.kind) && provider.supports(agent))
            .collect();
        match matches.as_slice() {
            [(name, provider)] => Ok((name.as_str(), *provider)),
            // A config.toml from before the antigravity kind has no profile
            // for it, and `alc config` alone does not say which one to add.
            // Not when the name is taken: `upsert` would rewrite that
            // profile for the new kind, base URL and model gone.
            [] if kind == Some(ProviderKind::Antigravity)
                && !self.providers.contains_key("antigravity") =>
            {
                bail!(
                    "provider profile or kind '{requested}' was not found for {agent}; {ADD_ANTIGRAVITY}"
                )
            }
            [] if kind == Some(ProviderKind::Codex)
                && matches!(agent, Agent::Hermes | Agent::Grok | Agent::Junie) =>
            {
                bail!("{}", agent.requirement())
            }
            [] => bail!(
                "provider profile or kind '{requested}' was not found for {agent}; {}",
                self.instead_of(kind, agent)
            ),
            _ => bail!(
                "more than one '{requested}' profile exists; choose one with `--provider <name>`"
            ),
        }
    }
}

impl Config {
    /// Whether `name` came with alc and nothing here relies on it: unchanged,
    /// nobody's fallback, and not the default of an agent that is installed or
    /// was given it by the user. Such a profile without a key or a login is
    /// not a problem to report.
    pub fn is_idle_starter(&self, name: &str, installed: &[Agent]) -> bool {
        self.providers
            .get(name)
            .is_some_and(|provider| Self::came_with_alc(name, provider))
            && !self
                .providers
                .values()
                .any(|provider| provider.fallback.iter().any(|next| next == name))
            && !Agent::ALL.into_iter().any(|agent| {
                self.defaults.get(agent) == name
                    && (self.defaults.is_explicit(agent) || installed.contains(&agent))
            })
    }

    /// Whether `provider` is the starter profile `name`, as this release or
    /// an earlier one wrote it. The starting models of `openai` and
    /// `openrouter` have changed, and a `config.toml` saved earlier still
    /// names the old ones: nobody chose them.
    fn came_with_alc(name: &str, provider: &Provider) -> bool {
        let Some(starter) = Self::default().providers.remove(name) else {
            return false;
        };
        let earlier: &[&str] = match starter.kind {
            ProviderKind::Openai => &["gpt-6.1-sol", "gpt-6-sol", "gpt-5.6-terra"],
            ProviderKind::Openrouter => &["anthropic/claude-sonnet-4.6"],
            _ => &[],
        };
        *provider == starter
            || earlier.contains(&provider.model.as_str())
                && Provider {
                    model: starter.model.clone(),
                    ..provider.clone()
                } == starter
    }

    /// What to do about a provider this config has no profile for: the commands
    /// that add a known kind, or the profiles there are.
    fn instead_of(&self, kind: Option<ProviderKind>, agent: Agent) -> String {
        if let Some(kind) = kind.filter(|kind| {
            // `upsert` rewrites a profile that has the name already.
            !self.providers.contains_key(kind.as_str())
                && !self.providers.values().any(|other| other.kind == *kind)
                && *kind != ProviderKind::Custom
        }) {
            let provider = Provider::for_kind(kind);
            if provider.supports(agent) {
                // An empty Codex model follows Codex.
                let model = if provider.model.is_empty() && kind != ProviderKind::Codex {
                    " --model <id>"
                } else {
                    ""
                };
                // Claude Code brings its own login to Anthropic.
                let native = kind == ProviderKind::Anthropic && agent == Agent::Claude;
                let key =
                    if matches!(provider.auth, AuthStyle::Bearer | AuthStyle::ApiKey) && !native {
                        format!(", then save its key with `alc config key {kind}`")
                    } else {
                        String::new()
                    };
                return format!("add it with `alc config upsert {kind} --kind {kind}{model}`{key}");
            }
        }
        let names: Vec<&str> = self
            .providers
            .iter()
            .filter(|(_, provider)| provider.supports(agent))
            .map(|(name, _)| name.as_str())
            .collect();
        if names.is_empty() {
            return format!("{}; run `alc config`", agent.requirement());
        }
        format!(
            "choose one of: {}; or add one with `alc config`",
            names.join(", ")
        )
    }
}

/// What adds the Antigravity profile to a config.toml written before it.
pub const ADD_ANTIGRAVITY: &str = "run `alc config upsert antigravity --kind antigravity`";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Credentials {
    pub version: u32,
    pub api_keys: BTreeMap<String, String>,
}

impl Credentials {
    fn normalized(mut self) -> Self {
        if self.version == 0 {
            self.version = CONFIG_VERSION;
        }
        self
    }

    /// The profile's key: from its variable, else the saved one.
    pub fn key_for(&self, profile: &str, provider: &Provider) -> Option<String> {
        provider.shell_key().or_else(|| {
            self.api_keys
                .get(profile)
                .filter(|value| !value.is_empty())
                .cloned()
        })
    }

    /// Refuses to take a gateway's key from the shell to the vendor.
    /// `agent` is the one being launched, if any.
    pub fn check_shell_key(
        &self,
        profile: &str,
        provider: &Provider,
        agent: Option<Agent>,
    ) -> Result<()> {
        if self
            .api_keys
            .get(profile)
            .is_some_and(|key| !key.is_empty())
        {
            return Ok(());
        }
        let Some(gateway) = provider.shell_gateway(shell) else {
            return Ok(());
        };
        let ShellGateway {
            key,
            address,
            host,
            vendor,
        } = &gateway;
        let adopt = match agent {
            Some(Agent::Gemini) => {
                "run `gemini` directly, alc cannot give it another address".to_owned()
            }
            _ => provider.adopt(profile, &gateway),
        };
        bail!(
            "{address} in this shell points to {host}, but profile '{profile}' would send {key} to {vendor}.\n\
             To use {host}: {adopt}\n\
             To use {vendor}: save its key with `alc config key {profile}`"
        )
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    pub dir: PathBuf,
    pub config: Config,
    pub credentials: Credentials,
}

impl Store {
    /// Statistics do not need keys. In offline mode even an unreadable
    /// credential store must not stop a report or prompt a Keychain read.
    pub(crate) fn load_without_credentials(override_dir: Option<PathBuf>) -> Result<Self> {
        let dir = match override_dir {
            Some(dir) => dir,
            None => config_dir()?,
        };
        let path = dir.join("config.toml");
        let config = if path.exists() {
            let text = fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            toml::from_str(&text).with_context(|| format!("failed to parse {}", path.display()))?
        } else {
            Config::default()
        };
        Ok(Self {
            dir,
            config,
            credentials: Credentials::default(),
        })
    }

    pub fn load(override_dir: Option<PathBuf>) -> Result<Self> {
        let dir = match override_dir {
            Some(dir) => dir,
            None => config_dir()?,
        };
        let config_path = dir.join("config.toml");
        let credentials_path = dir.join("credentials.toml");

        let config = if config_path.exists() {
            let text = fs::read_to_string(&config_path)
                .with_context(|| format!("failed to read {}", config_path.display()))?;
            toml::from_str(&text)
                .with_context(|| format!("failed to parse {}", config_path.display()))?
        } else {
            Config::default()
        };

        let credentials = if credentials_path.exists() {
            let text = fs::read_to_string(&credentials_path)
                .with_context(|| format!("failed to read {}", credentials_path.display()))?;
            toml::from_str::<Credentials>(&text)
                .with_context(|| format!("failed to parse {}", credentials_path.display()))?
                .normalized()
        } else {
            Credentials {
                version: CONFIG_VERSION,
                ..Credentials::default()
            }
        };

        Ok(Self {
            dir,
            config,
            credentials,
        })
    }

    pub fn ensure_saved(&self) -> Result<()> {
        if !self.config_path().exists() {
            self.save()?;
        }
        Ok(())
    }

    pub fn save(&self) -> Result<()> {
        self.config.validate()?;
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("failed to create {}", self.dir.display()))?;

        let config_text =
            toml::to_string_pretty(&self.config).context("failed to encode config")?;
        atomic_write(&self.config_path(), config_text.as_bytes(), false)?;

        let credentials_text =
            toml::to_string_pretty(&self.credentials).context("failed to encode credentials")?;
        atomic_write(&self.credentials_path(), credentials_text.as_bytes(), true)?;
        Ok(())
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    pub fn credentials_path(&self) -> PathBuf {
        self.dir.join("credentials.toml")
    }

    pub fn set_key(&mut self, profile: &str, value: String) {
        if value.is_empty() {
            self.credentials.api_keys.remove(profile);
        } else {
            self.credentials.api_keys.insert(profile.to_owned(), value);
        }
    }

    pub fn move_key(&mut self, from: &str, to: &str) {
        if from != to
            && let Some(value) = self.credentials.api_keys.remove(from)
        {
            self.credentials.api_keys.insert(to.to_owned(), value);
        }
    }
}

/// The directory of this run, when a plain `alc` would use another one.
static OTHER_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Remembers the directory given with `--config-dir`, for [`other_dir_note`].
pub fn remember_dir(dir: &Path) {
    let usual = config_dir().ok();
    if usual.is_none_or(|usual| resolved(&usual) != resolved(dir)) {
        let _ = OTHER_DIR.set(dir.to_owned());
    }
}

fn resolved(dir: &Path) -> PathBuf {
    crate::file_lock::canonical_path(dir).unwrap_or_else(|_| dir.to_owned())
}

/// What to add to a message that tells the user to run alc, when that command
/// would read and change the settings of another directory.
pub fn other_dir_note(message: &str) -> Option<String> {
    let dir = OTHER_DIR.get()?;
    names_alc_command(message).then(|| {
        format!(
            "this run used --config-dir {}; add it to the alc commands above",
            dir.display()
        )
    })
}

/// A command in backquotes, or a fix that is or ends with a command.
fn names_alc_command(message: &str) -> bool {
    message.starts_with("alc ")
        || ["`alc ", ": alc "]
            .iter()
            .any(|start| message.contains(start))
}

pub fn config_dir() -> Result<PathBuf> {
    if let Some(path) = env::var_os("ALC_CONFIG_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    default_config_dir_with(&|name| env::var_os(name))
}

/// The configuration directory alc uses when neither `--config-dir` nor
/// `ALC_CONFIG_DIR` names one, read from `env`.
pub(crate) fn default_config_dir_with(env: &dyn Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let var = |name: &str| env(name).filter(|value| !value.is_empty());
    #[cfg(windows)]
    {
        let base = var("APPDATA")
            .or_else(|| {
                var("USERPROFILE")
                    .map(|home| PathBuf::from(home).join("AppData/Roaming").into_os_string())
            })
            .context("APPDATA and USERPROFILE are both unavailable")?;
        Ok(PathBuf::from(base).join("alc"))
    }

    #[cfg(not(windows))]
    {
        if let Some(base) = var("XDG_CONFIG_HOME") {
            return Ok(PathBuf::from(base).join("alc"));
        }
        let home = var("HOME").context("HOME is unavailable")?;
        Ok(PathBuf::from(home).join(".config/alc"))
    }
}

/// The platform's per-user cache directory for alc, read from `env`: on
/// Windows `%LOCALAPPDATA%\alc`, which stays on this machine where the
/// configuration directory under `%APPDATA%` roams with the profile; on macOS
/// `~/Library/Caches/alc`; elsewhere `$XDG_CACHE_HOME/alc` or `~/.cache/alc`.
pub(crate) fn local_cache_dir_with(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name: &str| env(name).filter(|value| !value.is_empty());
    #[cfg(windows)]
    {
        var("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| var("USERPROFILE").map(|home| PathBuf::from(home).join("AppData/Local")))
            .map(|base| base.join("alc"))
    }
    #[cfg(target_os = "macos")]
    {
        var("HOME").map(|home| PathBuf::from(home).join("Library/Caches/alc"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .map(|base| base.join("alc"))
    }
}

pub fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("provider profile name cannot be empty");
    }
    if !name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        bail!("invalid provider profile '{name}'; use only letters, numbers, '-' and '_'");
    }
    Ok(())
}

/// How long a Windows rename that another program refuses is tried again.
///
/// Antivirus and the search indexer open a freshly written file for a moment,
/// without the delete sharing a rename over it needs; until they let go the
/// rename is refused as access denied or a sharing violation. That moment is
/// milliseconds on an idle machine (20,000 write-then-rename rounds here saw
/// no refusal at all, and no rename over 8 ms), but it stretches with load,
/// and a machine where starting one process takes seconds is exactly where it
/// was seen to outlast a single try. Git for Windows retries the same refusal
/// for about 1.3 s before asking; this allows twice that and a little more.
/// Past it the file is held by something that is not letting go - an editor,
/// a sync client - and the person is better told which file than kept waiting.
#[cfg(windows)]
const RENAME_PATIENCE: std::time::Duration = std::time::Duration::from_secs(3);

pub(crate) fn atomic_write(path: &Path, bytes: &[u8], secret: bool) -> Result<()> {
    #[cfg(windows)]
    return atomic_write_within(path, bytes, secret, RENAME_PATIENCE);
    #[cfg(not(windows))]
    atomic_write_within(path, bytes, secret, std::time::Duration::ZERO)
}

/// [`atomic_write`] of private data for a cache: the same unguessable temp
/// file and rename, without waiting for the bytes to reach the disk. alc's
/// usage caches carry a SHA-256 of their contents and are rebuilt when it
/// does not match, so a crash can only cost one rebuild; flushing tens of
/// megabytes on every report cost more than reading them.
pub(crate) fn atomic_write_cache(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(windows)]
    let patience = RENAME_PATIENCE;
    #[cfg(not(windows))]
    let patience = std::time::Duration::ZERO;
    write_and_rename(path, bytes, true, patience, false)
}

/// `atomic_write`, with how long a refused rename is retried on Windows
/// (`RENAME_PATIENCE` but in tests; unused elsewhere).
fn atomic_write_within(
    path: &Path,
    bytes: &[u8],
    secret: bool,
    patience: std::time::Duration,
) -> Result<()> {
    write_and_rename(path, bytes, secret, patience, true)
}

/// `atomic_write_within`, flushing the temp file to disk before the rename
/// only when `sync`.
fn write_and_rename(
    path: &Path,
    bytes: &[u8],
    secret: bool,
    patience: std::time::Duration,
    sync: bool,
) -> Result<()> {
    #[cfg(windows)]
    let _ = secret;
    #[cfg(not(windows))]
    let _ = patience;
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("config path has a non-UTF-8 file name")?;
    // A secret's temp path is unguessable and is created rather than
    // opened. The predictable `.<name>.tmp` is fine for a config file, but a
    // credential written through it can be captured by a symlink planted at
    // that path beforehand: `create(true)` follows one, so the secret lands
    // in the attacker's file and the rename then leaves the real path a
    // symlink to it, catching every later read and rotate too.
    let temp = if secret {
        let mut suffix = [0_u8; 9];
        getrandom::fill(&mut suffix)
            .map_err(|error| anyhow::anyhow!("failed to read system randomness: {error}"))?;
        let suffix: String = suffix.iter().map(|byte| format!("{byte:02x}")).collect();
        parent.join(format!(".{file_name}.{suffix}.tmp"))
    } else {
        parent.join(format!(".{file_name}.tmp"))
    };

    let mut options = OpenOptions::new();
    options.write(true);
    if secret {
        // Fails rather than opens if anything is already there, so there is
        // nothing to plant.
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if secret { 0o600 } else { 0o644 });
        if secret {
            options.custom_flags(libc::O_NOFOLLOW);
        }
    }
    let mut file = options
        .open(&temp)
        .with_context(|| format!("failed to open {}", temp.display()))?;
    file.write_all(bytes)?;
    if sync {
        file.sync_all()?;
    }
    drop(file);

    // `rename` replaces an existing file on every platform alc supports - on
    // Windows through `MOVEFILE_REPLACE_EXISTING` - so no remove comes first,
    // and none is wanted: it would only open a moment with no file at `path`,
    // and race a second writer of the same file into access-denied errors.
    // The temp file is completely written (and, when `sync`, flushed to disk)
    // and closed before the first try, and each try is the same single
    // rename, so a retry never exposes a partial file at `path`, and nothing
    // is opened again that a planted link could redirect. A cache write
    // (`sync` false) can still lose its bytes to a crash after the rename;
    // its readers check a digest and rebuild.
    #[cfg(windows)]
    let renamed = rename_patiently(&temp, path, patience);
    #[cfg(not(windows))]
    let renamed = fs::rename(&temp, path)
        .with_context(|| format!("failed to move {} to {}", temp.display(), path.display()));
    if renamed.is_err() {
        // The unguessable temp name means a failed rename would otherwise
        // leave a readable copy of the secret behind under a name nothing
        // will ever clean up.
        let _ = fs::remove_file(&temp);
    }
    renamed?;

    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Publish a staged file or restore a backup with the same Windows retry
/// policy as an atomic config write.
pub(crate) fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    return rename_patiently(from, to, RENAME_PATIENCE).map_err(std::io::Error::other);
    #[cfg(not(windows))]
    fs::rename(from, to)
}

/// Moves `temp` over `path`, trying again for up to `patience` while Windows
/// refuses because another program has one of the two open (see
/// `RENAME_PATIENCE`). Any other failure is reported at once - including an
/// access-denied refusal that waiting cannot clear: a destination that is a
/// directory or read-only.
#[cfg(windows)]
fn rename_patiently(temp: &Path, path: &Path, patience: std::time::Duration) -> Result<()> {
    use std::time::{Duration, Instant};
    let started = Instant::now();
    let mut pause = Duration::from_millis(5);
    loop {
        let error = match fs::rename(temp, path) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if let Some(reason) = never_replaceable(path) {
            return Err(error)
                .with_context(|| format!("failed to replace {}: it {reason}", path.display()));
        }
        let refused = refused_while_open(&error);
        let waited = started.elapsed();
        if refused && waited < patience {
            std::thread::sleep(pause.min(patience - waited));
            pause = (pause * 2).min(Duration::from_millis(250));
            continue;
        }
        if !refused {
            return Err(error).with_context(|| {
                format!("failed to move {} to {}", temp.display(), path.display())
            });
        }
        let waited = format!("{:.1}s", waited.as_secs_f64());
        let held = if held_open(path) {
            Some(path)
        } else if held_open(temp) {
            Some(temp)
        } else {
            None
        };
        return Err(error).with_context(|| match held {
            Some(held) => format!(
                "failed to replace {}: another program kept {} open for {waited}, and Windows \
                 refuses to replace a file while it is open; close whatever has it open (an \
                 editor, a sync client, a virus scan) and retry",
                path.display(),
                held.display()
            ),
            None => format!(
                "failed to replace {}: Windows refused for {waited} to move {} over it, and \
                 nothing has either file open now; check that {} is not read-only and that \
                 you may write to it, then retry",
                path.display(),
                temp.display(),
                path.display()
            ),
        });
    }
}

/// Why a rename over `path` will be refused however long it is retried, if
/// it will: Windows refuses to replace a directory or a read-only file with
/// the same access-denied error it gives while another program has the file
/// open, but those do not clear by waiting. Read without following a link.
#[cfg(windows)]
fn never_replaceable(path: &Path) -> Option<&'static str> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY;
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.is_dir() {
        Some("is a directory; move it out of the way and retry")
    } else if metadata.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 {
        Some(
            "is read-only; clear its read-only attribute (`attrib -r` or the file's Properties) \
             and retry",
        )
    } else {
        None
    }
}

/// Whether Windows refused a rename the way it does while another program
/// has the source or the destination open without delete sharing.
#[cfg(windows)]
pub(crate) fn refused_while_open(error: &std::io::Error) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    matches!(
        error.raw_os_error(),
        Some(code) if code == ERROR_ACCESS_DENIED as i32 || code == ERROR_SHARING_VIOLATION as i32
    )
}

/// Whether another program has `path` open in a way that stops it being
/// replaced: opening it for deletion, while sharing everything, is refused
/// as a sharing violation exactly then. Opened without following a link,
/// and closed at once; nothing is read or written.
#[cfg(windows)]
fn held_open(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let opened = OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    matches!(opened, Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
}

#[cfg(all(test, windows))]
mod rename_retry_tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    /// Opens `path` the way a scanner or an editor might: readable by others,
    /// but not deletable or replaceable while open.
    fn hold(path: &Path) -> fs::File {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .unwrap()
    }

    #[test]
    fn a_destination_held_for_a_moment_is_replaced_once_it_is_let_go() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ctl.token");
        fs::write(&path, b"old").unwrap();
        let held = hold(&path);
        // The case being fixed, shown rather than assumed: a single rename
        // over a held destination is refused.
        let side = temp.path().join("side");
        fs::write(&side, b"x").unwrap();
        let refused = fs::rename(&side, &path).unwrap_err();
        assert!(refused_while_open(&refused), "{refused:?}");

        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(held);
        });
        let started = Instant::now();
        atomic_write(&path, b"new", true).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(100));
        releaser.join().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let strays: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(strays.is_empty(), "left {} temp files", strays.len());
    }

    #[test]
    fn a_destination_held_past_the_patience_fails_saying_what_and_how_long() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ctl.token");
        fs::write(&path, b"old").unwrap();
        let held = hold(&path);
        let started = Instant::now();
        let error = atomic_write_within(&path, b"new", true, Duration::from_millis(200))
            .unwrap_err()
            .to_string();
        let took = started.elapsed();
        drop(held);
        // It names the file and says how long alc really waited: at least
        // the patience, and no more than the call took. Not exactly the
        // patience: the last try starts before it runs out, and on a loaded
        // machine one refused rename alone can take tens of milliseconds.
        let says = format!("kept {} open for ", path.display());
        let waited: f64 = error
            .split(&says)
            .nth(1)
            .and_then(|rest| rest.split('s').next())
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or_else(|| panic!("no time in: {error}"));
        assert!(
            waited >= 0.2,
            "said {waited}s, less than the patience: {error}"
        );
        let most = (took.as_secs_f64() * 10.0).ceil() / 10.0;
        assert!(
            waited <= most,
            "said {waited}s, but the call took {took:?}: {error}"
        );
        assert!(error.contains("retry"), "{error}");
        // Never a partial destination, and no copy of the secret left behind.
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    /// Access denied by a read-only destination or a directory in the way
    /// does not clear by waiting: said at once, not after the patience.
    #[test]
    fn a_read_only_or_directory_destination_fails_at_once() {
        for (case, says) in [
            ("read-only", "is read-only"),
            ("directory", "is a directory"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("taken");
            if case == "directory" {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, b"old").unwrap();
                let mut permissions = fs::metadata(&path).unwrap().permissions();
                permissions.set_readonly(true);
                fs::set_permissions(&path, permissions).unwrap();
            }
            let started = Instant::now();
            let error = atomic_write_within(&path, b"new", true, Duration::from_secs(60))
                .map_err(|error| format!("{error:#}"))
                .unwrap_err();
            // Far short of the minute it was given.
            assert!(started.elapsed() < Duration::from_secs(30), "{case}");
            assert!(error.contains(says), "{case}: {error}");
            assert!(!error.contains("another program"), "{case}: {error}");
            assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1, "{case}");
            if case == "read-only" {
                assert_eq!(fs::read(&path).unwrap(), b"old");
                let mut permissions = fs::metadata(&path).unwrap().permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                fs::set_permissions(&path, permissions).unwrap();
            }
        }
    }

    #[test]
    fn a_refusal_with_nothing_holding_the_file_does_not_blame_another_program() {
        // A directory in the way is refused as access denied too, but nothing
        // holds it: the message must not blame another program.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("taken");
        fs::create_dir(&path).unwrap();
        let error = atomic_write_within(&path, b"new", false, Duration::from_millis(50))
            .unwrap_err()
            .to_string();
        assert!(!error.contains("another program"), "{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alc_command_is_told_from_a_mention_of_alc() {
        for message in [
            "provider 'x' has no API key; save one with `alc config key x`",
            "alc models --refresh",
            "save the key the server was started with: alc config key local",
        ] {
            assert!(names_alc_command(message), "{message}");
        }
        for message in [
            "alc's bridge did not start",
            "the installed alc 3.1.0 is damaged",
        ] {
            assert!(!names_alc_command(message), "{message}");
        }
    }

    #[test]
    fn default_config_is_valid() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn a_gateway_in_the_shell_is_noticed_only_where_its_key_would_go_to_the_vendor() {
        fn shell(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
            let vars: BTreeMap<String, String> = vars
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            move |name| vars.get(name).cloned()
        }
        let url = "https://user:password@gw.example/v1";
        let of = |kind, change: &dyn Fn(&mut Provider)| {
            let mut provider = Provider::for_kind(kind);
            change(&mut provider);
            provider
        };
        for (kind, key, address, command) in [
            (
                ProviderKind::Anthropic,
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_BASE_URL",
                "alc config upsert x --base-url \"$ANTHROPIC_BASE_URL\"",
            ),
            (
                ProviderKind::Anthropic,
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_HOST",
                "alc config upsert x --base-url \"$ANTHROPIC_HOST\"",
            ),
            (
                ProviderKind::Openai,
                "OPENAI_API_KEY",
                "OPENAI_API_BASE",
                "alc config upsert x --base-url \"$OPENAI_API_BASE\"",
            ),
            (
                ProviderKind::Openrouter,
                "OPENROUTER_API_KEY",
                "OPENROUTER_HOST",
                "alc config upsert x --base-url <its OpenAI-compatible address>",
            ),
            (
                ProviderKind::Google,
                "GEMINI_API_KEY",
                "GOOGLE_GEMINI_BASE_URL",
                "alc config upsert x --base-url <its OpenAI-compatible address>",
            ),
        ] {
            let provider = of(kind, &|_| {});
            let found = provider.shell_gateway(shell(&[(key, "k"), (address, url)]));
            let found = found.unwrap_or_else(|| panic!("{kind} {address}"));
            assert_eq!((found.key, found.address), (key, address));
            assert_eq!(found.host, "gw.example");
            assert_eq!(provider.adopt("x", &found), command);
        }

        let both = [("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_BASE_URL", url)];
        let anthropic = of(ProviderKind::Anthropic, &|_| {});
        // No key in the shell, no address, or the vendor's own address.
        for vars in [
            vec![("ANTHROPIC_BASE_URL", url)],
            vec![("ANTHROPIC_API_KEY", ""), ("ANTHROPIC_BASE_URL", url)],
            vec![("ANTHROPIC_API_KEY", "k")],
            vec![("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_BASE_URL", "")],
            vec![
                ("ANTHROPIC_API_KEY", "k"),
                ("ANTHROPIC_BASE_URL", "https://api.anthropic.com:443/v1"),
            ],
            // A proxy on this machine, and alc's own observer.
            vec![
                ("ANTHROPIC_API_KEY", "k"),
                ("ANTHROPIC_BASE_URL", "http://127.0.0.1:8080/x"),
                ("ANTHROPIC_HOST", "http://localhost:4000"),
                ("ANTHROPIC_API_BASE", "http://[::1]:4000"),
            ],
        ] {
            assert_eq!(anthropic.shell_gateway(shell(&vars)), None, "{vars:?}");
        }
        // A key the profile names itself, and a profile already moved.
        for change in [
            &(|p: &mut Provider| p.api_key_env = Some("TEAM_KEY".into())) as &dyn Fn(&mut Provider),
            &|p| p.base_url = Some(url.into()),
            &|p| p.anthropic_base_url = Some(url.into()),
        ] {
            let provider = of(ProviderKind::Anthropic, change);
            assert_eq!(provider.shell_gateway(shell(&both)), None);
        }

        // Claude Code's own login goes past the gateway.
        let note = |provider: &Provider, vars: &[(&str, &str)]| {
            provider.login_past_gateway("x", shell(vars))
        };
        let address = ("ANTHROPIC_BASE_URL", url);
        let moved = "alc config upsert x --base-url \"$ANTHROPIC_BASE_URL\"";
        let (problem, fix) = note(&anthropic, &[address, ("ANTHROPIC_AUTH_TOKEN", "t")]).unwrap();
        assert!(problem.contains("points to gw.example,"), "{problem}");
        assert_eq!(
            fix,
            format!("{moved} --auth bearer --api-key-env ANTHROPIC_AUTH_TOKEN")
        );
        assert_eq!(note(&anthropic, &[address]).unwrap().1, moved);
        // A session of alc on another profile leaves an empty token behind.
        assert_eq!(
            note(&anthropic, &[address, ("ANTHROPIC_AUTH_TOKEN", "")]),
            None
        );
        // No address, and a key that stops the launch before this.
        for vars in [
            &[("ANTHROPIC_BASE_URL", "")][..],
            &[address, ("ANTHROPIC_API_KEY", "k")],
        ] {
            assert_eq!(note(&anthropic, vars), None, "{vars:?}");
        }
        let login = of(ProviderKind::Anthropic, &|p| p.auth = AuthStyle::Native);
        assert_eq!(note(&login, &[address]), None);
        let named = of(ProviderKind::Anthropic, &|p| {
            p.anthropic_base_url = Some("https://api.anthropic.com".into());
        });
        let fix = note(&named, &[address]).unwrap().1;
        assert!(fix.contains("--anthropic-base-url"), "{fix}");

        // The address that decides is the one the key goes to.
        let half = of(ProviderKind::Anthropic, &|p| {
            p.base_url = Some(url.into());
            p.anthropic_base_url = Some("https://api.anthropic.com".into());
        });
        let found = half.shell_gateway(shell(&both)).unwrap();
        assert_eq!(
            half.adopt("x", &found),
            "alc config upsert x --anthropic-base-url \"$ANTHROPIC_BASE_URL\""
        );
        let openai = of(ProviderKind::Openai, &|p| {
            p.anthropic_base_url = Some("https://other.example".into());
        });
        let vars = [("OPENAI_API_KEY", "k"), ("OPENAI_BASE_URL", url)];
        assert!(openai.shell_gateway(shell(&vars)).is_some());
        let messages = of(ProviderKind::Openai, &|p| {
            p.protocol = Protocol::AnthropicMessages;
            p.anthropic_base_url = Some(url.into());
        });
        assert_eq!(messages.shell_gateway(shell(&vars)), None);
        // Without an address, an agent's own entry for the vendor is used.
        let bare = of(ProviderKind::Openrouter, &|p| p.base_url = None);
        let vars = [("OPENROUTER_API_KEY", "k"), ("OPENROUTER_HOST", url)];
        assert!(bare.shell_gateway(shell(&vars)).is_some());
    }

    #[test]
    fn headers_in_the_shell_stay_with_the_address_beside_them() {
        let headers = [
            ("ANTHROPIC_CUSTOM_HEADERS", "a: b"),
            ("OPENAI_CUSTOM_HEADERS", "a: b"),
            ("OPENAI_ORG_ID", "o"),
        ];
        let foreign = |provider: &Provider, addresses: &[(&str, &str)]| {
            let vars: BTreeMap<_, _> = headers.iter().chain(addresses).copied().collect();
            provider.foreign_headers(|name| vars.get(name).map(|value| (*value).to_owned()))
        };
        let openai = ["OPENAI_CUSTOM_HEADERS", "OPENAI_ORG_ID"];
        let anthropic = ["ANTHROPIC_CUSTOM_HEADERS"];
        let all = [&anthropic[..], &openai].concat();
        let of = Provider::for_kind;
        let gateway = |kind| Provider {
            base_url: Some("https://gw.example/v1".into()),
            ..of(kind)
        };
        let shell = [
            ("ANTHROPIC_BASE_URL", "https://gw.example/anthropic"),
            ("OPENAI_BASE_URL", "https://gw.example/v1"),
        ];

        // No address in the shell: the vendor's, or possibly a gateway's.
        assert_eq!(foreign(&of(ProviderKind::Openrouter), &[]), all);
        assert_eq!(foreign(&of(ProviderKind::Openai), &[]), anthropic);
        assert_eq!(foreign(&of(ProviderKind::Anthropic), &[]), openai);
        for kind in [ProviderKind::Custom, ProviderKind::Openai] {
            assert!(foreign(&gateway(kind), &[]).is_empty(), "{kind}");
        }
        // With one, only a profile on that server gets them.
        assert!(foreign(&gateway(ProviderKind::Custom), &shell).is_empty());
        for provider in [
            of(ProviderKind::Openrouter),
            of(ProviderKind::Openai),
            of(ProviderKind::Anthropic),
        ] {
            assert_eq!(foreign(&provider, &shell), all, "{}", provider.kind);
        }

        let gemini = ["GEMINI_CLI_CUSTOM_HEADERS"];
        let google = |address: &str| {
            let vars = [(gemini[0], "a: b"), ("GOOGLE_GEMINI_BASE_URL", address)];
            let vars = BTreeMap::from(vars);
            of(ProviderKind::Google)
                .foreign_headers(|name| vars.get(name).map(|value| (*value).to_owned()))
        };
        assert_eq!(google("https://gw.example"), gemini);
        assert!(google("").is_empty());
    }

    #[test]
    fn a_gateways_token_in_the_shell_stays_out_of_other_requests() {
        const ALL: [&str; 3] = [
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
        ];
        let unwanted = |provider: &Provider, has_key, shell: &[(&str, &str)]| {
            let vars: BTreeMap<_, _> = shell.iter().copied().collect();
            provider
                .unwanted_gateway(has_key, |name| vars.get(name).map(|v| (*v).to_owned()))
                .to_vec()
        };
        let token = ("ANTHROPIC_AUTH_TOKEN", "t");
        let address = ("ANTHROPIC_BASE_URL", "https://gw.example");
        let anthropic = Provider::for_kind(ProviderKind::Anthropic);
        let custom = Provider {
            protocol: Protocol::AnthropicMessages,
            base_url: Some("https://own.example".into()),
            ..Provider::for_kind(ProviderKind::Custom)
        };

        // The profile has a credential, or needs none.
        for shell in [&[token][..], &[token, address]] {
            assert_eq!(unwanted(&anthropic, true, shell), ALL);
            assert_eq!(unwanted(&custom, true, shell), ALL);
            assert_eq!(unwanted(&custom, false, shell), ALL);
        }
        // An agent's own login at Anthropic: only a gateway's token is wrong.
        assert_eq!(unwanted(&anthropic, false, &[token, address]), ALL);
        assert!(unwanted(&anthropic, false, &[token]).is_empty());

        // No token, or it is the profile's key.
        assert!(unwanted(&anthropic, true, &[address]).is_empty());
        assert!(unwanted(&anthropic, true, &[("ANTHROPIC_AUTH_TOKEN", ""), address]).is_empty());
        let adopted = Provider {
            api_key_env: Some("ANTHROPIC_AUTH_TOKEN".into()),
            ..custom
        };
        assert!(unwanted(&adopted, true, &[token, address]).is_empty());
        // OpenAI's API has no use for it.
        let openai = Provider::for_kind(ProviderKind::Openai);
        assert!(unwanted(&openai, true, &[token, address]).is_empty());
    }

    #[test]
    fn default_config_has_no_explicit_defaults() {
        let config = Config::default();
        for agent in Agent::ALL {
            assert!(
                !config.defaults.is_explicit(agent),
                "{agent} should not be explicit on a fresh config"
            );
        }
        // `get` still resolves through `Agent::default_provider()`.
        assert_eq!(config.defaults.get(Agent::Claude), "anthropic");
        assert_eq!(config.defaults.get(Agent::Qwen), "openai");
    }

    #[test]
    fn provider_kind_fallback_resolves_unique_profile() {
        let mut config = Config::default();
        config.providers.remove("openrouter");
        config.providers.insert(
            "work".to_owned(),
            Provider::for_kind(ProviderKind::Openrouter),
        );
        config.defaults.set(Agent::Opencode, "work");

        let (name, _) = config.resolve(Agent::Claude, Some("openrouter")).unwrap();
        assert_eq!(name, "work");
    }

    #[test]
    fn credentials_prefer_environment() {
        let profile = format!("test-{}", std::process::id());
        let env_name = format!("ALC_TEST_KEY_{}", std::process::id());
        let mut provider = Provider::for_kind(ProviderKind::Openai);
        provider.api_key_env = Some(env_name.clone());
        let mut credentials = Credentials::default();
        credentials.api_keys.insert(profile.clone(), "saved".into());

        // SAFETY: this test uses a process-unique variable and does not run code that reads it concurrently.
        unsafe { env::set_var(&env_name, "environment") };
        assert_eq!(
            credentials.key_for(&profile, &provider).as_deref(),
            Some("environment")
        );
        // SAFETY: same process-unique test variable as above.
        unsafe { env::remove_var(&env_name) };
    }

    /// The CLI calls `--anthropic-base-url` the address Claude Code uses, so
    /// that is where the address of an Anthropic-only gateway goes.
    #[test]
    fn an_anthropic_only_gateway_needs_one_address_in_either_field() {
        let problem = |protocol, base: &str, anthropic: &str| {
            let mut provider = Provider::for_kind(ProviderKind::Custom);
            provider.model = "m".into();
            provider.protocol = protocol;
            provider.base_url = Some(base.into());
            provider.anthropic_base_url = Some(anthropic.into());
            let mut config = Config::default();
            config.providers.insert("gw".into(), provider.clone());
            let refused = config.validate().err().map(|error| error.to_string());
            (provider, refused)
        };
        let url = "https://gw.example/anthropic";
        for (base, anthropic) in [("", url), (url, ""), (url, url)] {
            let (provider, refused) = problem(Protocol::AnthropicMessages, base, anthropic);
            assert_eq!(refused, None);
            assert_eq!(provider.effective_base_url(), Some(url));
            assert_eq!(provider.effective_anthropic_base_url(), Some(url));
        }
        let (_, refused) = problem(Protocol::OpenaiChat, "", url);
        assert!(
            refused
                .unwrap()
                .contains("set protocol to anthropic-messages")
        );
        for protocol in [Protocol::OpenaiChat, Protocol::AnthropicMessages] {
            let (_, refused) = problem(protocol, "", "");
            assert_eq!(refused.unwrap(), "custom provider 'gw' needs a base_url");
        }
        // The address of another kind is its vendor's, never the other field's.
        let mut openai = Provider::for_kind(ProviderKind::Openai);
        openai.base_url = None;
        openai.anthropic_base_url = Some(url.into());
        assert_eq!(openai.effective_base_url(), None);
    }

    #[test]
    fn an_address_no_agent_can_use_is_refused_without_repeating_it() {
        let mut config = Config::default();
        let mut provider = Provider::for_kind(ProviderKind::Custom);
        provider.model = "m".into();
        for (address, refusal) in [
            ("https://gw.example/team/v1/", None),
            ("http://[::1]:8080", None),
            ("gw.example/v1", Some("full address")),
            ("localhost:8000/v1", Some("full address")),
            ("ftp://gw.example/v1", Some("full address")),
            ("https://gw.example/v1 ", Some("full address")),
            (
                "https://gw.example/v1?key=sk-secret",
                Some("leave that part"),
            ),
            ("https://gw.example/v1?", Some("leave that part")),
            ("https://gw.example/#/v1", Some("leave that part")),
        ] {
            for anthropic in [false, true] {
                provider.base_url = Some("https://gw.example/v1".into());
                provider.anthropic_base_url = None;
                *(if anthropic {
                    &mut provider.anthropic_base_url
                } else {
                    &mut provider.base_url
                }) = Some(address.into());
                config.providers.insert("work".into(), provider.clone());
                match (config.validate(), refusal) {
                    (Ok(()), None) => {}
                    (Err(error), Some(text)) => {
                        let error = error.to_string();
                        assert!(error.contains(text), "{address}: {error}");
                        assert!(!error.contains("sk-secret"), "{error}");
                    }
                    (result, _) => panic!("{address}: {result:?}"),
                }
            }
        }
    }

    #[test]
    fn save_round_trip_keeps_credentials_separate() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::load(Some(temp.path().to_owned())).unwrap();
        store.set_key("openai", "top-secret".to_owned());
        store.save().unwrap();

        let config_text = fs::read_to_string(store.config_path()).unwrap();
        assert!(!config_text.contains("top-secret"));
        let loaded = Store::load(Some(temp.path().to_owned())).unwrap();
        assert_eq!(loaded.credentials.api_keys["openai"], "top-secret");
    }

    #[test]
    fn provider_configs_from_v01_load_without_reasoning_effort() {
        let provider: Provider = toml::from_str(
            r#"
kind = "codex"
model = ""
protocol = "codex-native"
auth = "native"
enabled = true
"#,
        )
        .unwrap();
        assert_eq!(provider.kind, ProviderKind::Codex);
        assert_eq!(provider.reasoning_effort, None);
    }

    #[test]
    fn legacy_three_key_defaults_still_load_and_fall_back() {
        let config: Config = toml::from_str(
            r#"
version = 1
[defaults]
claude = "anthropic"
codex = "codex"
opencode = "openrouter"
[providers.anthropic]
kind = "anthropic"
model = "sonnet"
protocol = "anthropic-messages"
auth = "api-key"
enabled = true
[providers.codex]
kind = "codex"
model = ""
protocol = "codex-native"
auth = "native"
enabled = true
[providers.openrouter]
kind = "openrouter"
model = "anthropic/claude-sonnet-4.6"
protocol = "dual"
auth = "bearer"
enabled = true
"#,
        )
        .unwrap();
        assert_eq!(config.defaults.get(Agent::Claude), "anthropic");
        assert_eq!(config.defaults.get(Agent::Pi), "anthropic"); // implicit fallback
        assert!(config.defaults.is_explicit(Agent::Claude));
        assert!(config.defaults.is_explicit(Agent::Codex));
        assert!(config.defaults.is_explicit(Agent::Opencode));
        assert!(!config.defaults.is_explicit(Agent::Pi));
        // openai profile is absent, so the implicit qwen fallback must not fail validation
        config.validate().unwrap();
    }

    #[test]
    fn native_compatibility_matrix_matches_the_documented_capabilities() {
        let by_kind = |kind| Provider::for_kind(kind);
        // The Antigravity CLI runs on its own login and the Codex one;
        // Gemini CLI runs only on Google profiles.
        let codex_agents: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|agent| {
                !matches!(
                    agent,
                    Agent::Gemini | Agent::Hermes | Agent::Grok | Agent::Junie
                )
            })
            .collect();
        let every_agent_but_agy_and_gemini: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|agent| !matches!(agent, Agent::Agy | Agent::Gemini))
            .collect();
        let cases: &[(Provider, &[Agent])] = &[
            (by_kind(ProviderKind::Codex), codex_agents.as_slice()),
            // anthropic: everything except codex CLI
            (
                by_kind(ProviderKind::Anthropic),
                &[
                    Agent::Claude,
                    Agent::Opencode,
                    Agent::Pi,
                    Agent::Copilot,
                    Agent::Goose,
                    Agent::Qwen,
                    Agent::Kimi,
                    Agent::Kilo,
                    Agent::Aider,
                    Agent::Crush,
                    Agent::Openhands,
                    Agent::Vibe,
                    Agent::Cline,
                    Agent::Hermes,
                    Agent::Grok,
                    Agent::Junie,
                ],
            ),
            // openai (responses+chat): everything except claude
            (
                by_kind(ProviderKind::Openai),
                &[
                    Agent::Codex,
                    Agent::Opencode,
                    Agent::Pi,
                    Agent::Copilot,
                    Agent::Goose,
                    Agent::Qwen,
                    Agent::Kimi,
                    Agent::Kilo,
                    Agent::Aider,
                    Agent::Crush,
                    Agent::Openhands,
                    Agent::Vibe,
                    Agent::Cline,
                    Agent::Hermes,
                    Agent::Grok,
                    Agent::Junie,
                ],
            ),
            // openrouter (dual): every agent but agy and gemini
            (
                by_kind(ProviderKind::Openrouter),
                every_agent_but_agy_and_gemini.as_slice(),
            ),
            // antigravity: agy's own login, for agy alone
            (by_kind(ProviderKind::Antigravity), &[Agent::Agy]),
            // google: every agent except claude, codex, and agy (gemini included)
            (
                by_kind(ProviderKind::Google),
                &[
                    Agent::Opencode,
                    Agent::Pi,
                    Agent::Copilot,
                    Agent::Goose,
                    Agent::Qwen,
                    Agent::Kimi,
                    Agent::Kilo,
                    Agent::Aider,
                    Agent::Gemini,
                    Agent::Crush,
                    Agent::Openhands,
                    Agent::Vibe,
                    Agent::Cline,
                    Agent::Hermes,
                    Agent::Grok,
                    Agent::Junie,
                ],
            ),
        ];
        for (provider, expected) in cases {
            for agent in Agent::ALL {
                assert_eq!(
                    provider.supports_natively(agent),
                    expected.contains(&agent),
                    "{} × {agent}",
                    provider.kind
                );
            }
        }
    }

    #[test]
    fn every_preset_reaches_every_agent_natively_or_through_the_bridge() {
        for kind in ProviderKind::ALL {
            let provider = Provider::for_kind(kind);
            for agent in Agent::ALL {
                // A custom profile has no URL until the user gives it one,
                // agy's login is agy's alone, and Gemini CLI speaks only Google.
                let expected = if agent == Agent::Gemini {
                    kind == ProviderKind::Google
                } else {
                    match kind {
                        ProviderKind::Custom => provider.supports_natively(agent),
                        ProviderKind::Codex => {
                            !matches!(agent, Agent::Hermes | Agent::Grok | Agent::Junie)
                        }
                        ProviderKind::Antigravity => agent == Agent::Agy,
                        _ => true,
                    }
                };
                assert_eq!(provider.supports(agent), expected, "{kind} × {agent}");
            }
        }
        let wire = |kind, agent| Provider::for_kind(kind).bridge_wire(agent);
        assert_eq!(
            wire(ProviderKind::Openai, Agent::Claude),
            Some(ApiWire::Responses)
        );
        assert_eq!(wire(ProviderKind::Groq, Agent::Claude), Some(ApiWire::Chat));
        assert_eq!(wire(ProviderKind::Groq, Agent::Codex), Some(ApiWire::Chat));
        assert_eq!(
            wire(ProviderKind::Anthropic, Agent::Codex),
            Some(ApiWire::Messages)
        );
        assert_eq!(
            wire(ProviderKind::Anthropic, Agent::Agy),
            Some(ApiWire::Messages)
        );
        assert_eq!(wire(ProviderKind::Ollama, Agent::Agy), Some(ApiWire::Chat));
        // Nothing to translate for an agent that speaks the wire itself.
        assert_eq!(wire(ProviderKind::Anthropic, Agent::Claude), None);
        assert_eq!(wire(ProviderKind::Groq, Agent::Pi), None);
        assert_eq!(wire(ProviderKind::Codex, Agent::Claude), None);
        assert_eq!(wire(ProviderKind::Antigravity, Agent::Codex), None);
    }

    #[test]
    fn preset_kinds_carry_urls_keys_and_claude_support() {
        let cases = [
            (
                ProviderKind::Deepseek,
                "https://api.deepseek.com/v1",
                Some("https://api.deepseek.com/anthropic"),
                "DEEPSEEK_API_KEY",
                "deepseek-v4-pro",
            ),
            (
                ProviderKind::Moonshot,
                "https://api.moonshot.ai/v1",
                Some("https://api.moonshot.ai/anthropic"),
                "MOONSHOT_API_KEY",
                "kimi-k3.1-pro",
            ),
            (
                ProviderKind::Zai,
                "https://api.z.ai/api/paas/v4",
                Some("https://api.z.ai/api/anthropic"),
                "ZAI_API_KEY",
                "glm-5.4",
            ),
            (
                ProviderKind::Minimax,
                "https://api.minimax.io/v1",
                Some("https://api.minimax.io/anthropic"),
                "MINIMAX_API_KEY",
                "MiniMax-M4",
            ),
            (
                ProviderKind::Groq,
                "https://api.groq.com/openai/v1",
                None,
                "GROQ_API_KEY",
                "openai/gpt-oss-120b",
            ),
            (
                ProviderKind::Xai,
                "https://api.x.ai/v1",
                None,
                "XAI_API_KEY",
                "grok-4.7",
            ),
            (
                ProviderKind::Google,
                "https://generativelanguage.googleapis.com/v1beta/openai",
                None,
                "GEMINI_API_KEY",
                "gemini-3.8-flash",
            ),
            (
                ProviderKind::Mistral,
                "https://api.mistral.ai/v1",
                None,
                "MISTRAL_API_KEY",
                "mistral-large-4-0",
            ),
            (
                ProviderKind::Alibaba,
                "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
                Some("https://dashscope-intl.aliyuncs.com/apps/anthropic"),
                "DASHSCOPE_API_KEY",
                "qwen4-max",
            ),
            (
                ProviderKind::Cerebras,
                "https://api.cerebras.ai/v1",
                None,
                "CEREBRAS_API_KEY",
                "gpt-oss-120b",
            ),
            (
                ProviderKind::Together,
                "https://api.together.ai/v1",
                Some("https://api.together.ai"),
                "TOGETHER_API_KEY",
                "moonshotai/Kimi-K3.1-Pro",
            ),
            (
                ProviderKind::Fireworks,
                "https://api.fireworks.ai/inference/v1",
                Some("https://api.fireworks.ai/inference"),
                "FIREWORKS_API_KEY",
                "accounts/fireworks/models/kimi-k3p1-pro",
            ),
            (
                ProviderKind::Deepinfra,
                "https://api.deepinfra.com/v1/openai",
                Some("https://api.deepinfra.com/anthropic"),
                "DEEPINFRA_API_KEY",
                "moonshotai/Kimi-K3.1-Pro",
            ),
            (
                ProviderKind::Nvidia,
                "https://integrate.api.nvidia.com/v1",
                None,
                "NVIDIA_API_KEY",
                "nvidia/nemotron-3-ultra-550b-a55b",
            ),
            (
                ProviderKind::Huggingface,
                "https://router.huggingface.co/v1",
                Some("https://router.huggingface.co"),
                "HF_TOKEN",
                "zai-org/GLM-5.3",
            ),
            (
                ProviderKind::Sambanova,
                "https://api.sambanova.ai/v1",
                Some("https://api.sambanova.ai"),
                "SAMBANOVA_API_KEY",
                "MiniMax-M3.1-Flash",
            ),
        ];
        for (kind, base, anthropic, key_env, model) in cases {
            let provider = Provider::for_kind(kind);
            assert_eq!(provider.base_url.as_deref(), Some(base), "{kind}");
            assert_eq!(provider.anthropic_base_url.as_deref(), anthropic, "{kind}");
            assert_eq!(provider.api_key_env.as_deref(), Some(key_env), "{kind}");
            assert_eq!(provider.model, model, "{kind}");
            assert_eq!(provider.protocol, Protocol::OpenaiChat, "{kind}");
            assert_eq!(provider.auth, AuthStyle::Bearer, "{kind}");
            // Anthropic-compatible presets serve Claude Code themselves; the
            // rest reach it through the bridge.
            assert_eq!(
                provider.supports_natively(Agent::Claude),
                anthropic.is_some(),
                "{kind}"
            );
            assert!(provider.supports(Agent::Claude), "{kind}");
            // alc uses none of them over the Responses API, so Codex CLI
            // runs on the bridge's Chat Completions translation.
            assert!(!provider.supports_natively(Agent::Codex), "{kind}");
            assert_eq!(
                provider.bridge_wire(Agent::Codex),
                Some(ApiWire::Chat),
                "{kind}"
            );
            assert!(
                provider.supports(Agent::Pi) && provider.supports(Agent::Opencode),
                "{kind}"
            );
        }
    }

    #[test]
    fn every_kind_is_spelled_the_same_in_the_file_and_on_the_command_line() {
        for kind in ProviderKind::ALL {
            assert_eq!(
                kind.as_str().parse::<ProviderKind>().unwrap(),
                kind,
                "{kind}"
            );
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::String(kind.as_str().to_owned()),
                "{kind}"
            );
        }
    }

    #[test]
    fn the_newer_presets_answer_to_the_names_people_use() {
        for (spelling, kind) in [
            ("mistralai", ProviderKind::Mistral),
            ("dashscope", ProviderKind::Alibaba),
            ("Model-Studio", ProviderKind::Alibaba),
            ("bailian", ProviderKind::Alibaba),
            ("togetherai", ProviderKind::Together),
            ("together-ai", ProviderKind::Together),
            ("fireworks-ai", ProviderKind::Fireworks),
            ("deep-infra", ProviderKind::Deepinfra),
            ("nim", ProviderKind::Nvidia),
            ("nvidia-nim", ProviderKind::Nvidia),
            ("hf", ProviderKind::Huggingface),
            ("Hugging-Face", ProviderKind::Huggingface),
            ("samba-nova", ProviderKind::Sambanova),
        ] {
            assert_eq!(
                spelling.parse::<ProviderKind>().unwrap(),
                kind,
                "{spelling}"
            );
        }
        // A preset's two addresses are one vendor's: a profile left on them
        // is on the vendor's server whichever one a request goes to.
        for kind in ProviderKind::ALL {
            let provider = Provider::for_kind(kind);
            for url in [kind.default_base_url(), kind.default_anthropic_base_url()]
                .into_iter()
                .flatten()
            {
                assert!(provider.is_on_vendor_server(url), "{kind}: {url}");
            }
        }
    }

    #[test]
    fn llama_cpp_is_a_kind_of_its_own_with_llama_servers_defaults() {
        for spelling in [
            "llamacpp",
            "llama.cpp",
            "Llama-CPP",
            "llama_cpp",
            "llama-server",
        ] {
            assert_eq!(
                spelling.parse::<ProviderKind>().unwrap(),
                ProviderKind::Llamacpp,
                "{spelling}"
            );
        }
        let provider = Provider::for_kind(ProviderKind::Llamacpp);
        assert_eq!(provider.kind.to_string(), "llamacpp");
        assert_eq!(
            provider.base_url.as_deref(),
            Some("http://localhost:8080/v1")
        );
        assert_eq!(provider.protocol, Protocol::Dual);
        assert_eq!(provider.auth, AuthStyle::None);
        assert_eq!(provider.api_key_env.as_deref(), Some("LLAMA_API_KEY"));
        assert!(
            provider.model.is_empty(),
            "the model is the server's to name"
        );
        let saved = toml::to_string(&provider).unwrap();
        assert!(saved.contains("kind = \"llamacpp\""), "{saved}");
    }

    /// llama.cpp, vLLM and Ollama all answer Anthropic Messages at their root,
    /// so Claude Code is theirs whichever OpenAI flavour a profile names for
    /// the other agents - including the chat-only vLLM profiles people wrote
    /// for a llama-server before alc knew the kind.
    #[test]
    fn a_local_server_serves_claude_at_its_root_whatever_its_protocol() {
        let model = |kind, base: &str, protocol| {
            let mut provider = Provider::for_kind(kind);
            provider.model = "qwen3.8-27b".into();
            provider.base_url = Some(base.into());
            provider.protocol = protocol;
            provider
        };
        for (provider, root) in [
            (
                model(
                    ProviderKind::Llamacpp,
                    "http://127.0.0.1:8080/v1",
                    Protocol::Dual,
                ),
                "http://127.0.0.1:8080",
            ),
            (
                model(
                    ProviderKind::Vllm,
                    "http://gpu:8000/v1/",
                    Protocol::OpenaiChat,
                ),
                "http://gpu:8000",
            ),
            (
                model(
                    ProviderKind::Vllm,
                    "http://gpu:8000/v1",
                    Protocol::OpenaiResponses,
                ),
                "http://gpu:8000",
            ),
            (
                model(
                    ProviderKind::Ollama,
                    "http://gpu-box:11434/v1",
                    Protocol::Dual,
                ),
                "http://gpu-box:11434",
            ),
            (
                model(
                    ProviderKind::Ollama,
                    "http://localhost:11434",
                    Protocol::Dual,
                ),
                "http://localhost:11434",
            ),
        ] {
            assert!(provider.speaks_anthropic(), "{}", provider.kind);
            assert!(provider.supports(Agent::Claude), "{}", provider.kind);
            assert_eq!(
                provider.effective_anthropic_base_url(),
                Some(root),
                "{}",
                provider.kind
            );
        }

        // A hosted endpoint follows the same rule, whichever field names it.
        let mut openrouter = Provider::for_kind(ProviderKind::Openrouter);
        openrouter.base_url = Some("https://openrouter.ai/api/v1".into());
        assert_eq!(
            openrouter.effective_anthropic_base_url(),
            Some("https://openrouter.ai/api")
        );
        let mut gateway = Provider::for_kind(ProviderKind::Custom);
        gateway.protocol = Protocol::AnthropicMessages;
        for (configured, root) in [
            ("https://gw.example/team/v1", "https://gw.example/team"),
            ("https://gw.example/team/v1/", "https://gw.example/team"),
            ("https://gw.example/team/", "https://gw.example/team"),
            ("https://gw.example/team", "https://gw.example/team"),
            ("https://gw.example/v1beta", "https://gw.example/v1beta"),
        ] {
            gateway.anthropic_base_url = Some(configured.into());
            assert_eq!(gateway.effective_anthropic_base_url(), Some(root));
        }
        assert!(!Provider::for_kind(ProviderKind::Openai).speaks_anthropic());
    }

    #[test]
    fn llama_cpp_reaches_every_agent() {
        let mut provider = Provider::for_kind(ProviderKind::Llamacpp);
        provider.model = "qwen3.8-27b".into();
        for agent in Agent::ALL {
            // The Antigravity CLI through the bridge; Gemini CLI speaks only
            // Google; everything else itself.
            assert_eq!(
                provider.supports_natively(agent),
                !matches!(agent, Agent::Agy | Agent::Gemini),
                "{agent}"
            );
            assert_eq!(provider.supports(agent), agent != Agent::Gemini, "{agent}");
        }
        // A chat-only profile reaches Codex, which needs Responses, through
        // the bridge.
        provider.protocol = Protocol::OpenaiChat;
        assert!(!provider.supports_natively(Agent::Codex));
        assert_eq!(provider.bridge_wire(Agent::Codex), Some(ApiWire::Chat));
        assert!(provider.supports(Agent::Claude));
    }

    #[test]
    fn a_turned_off_profile_says_so_rather_than_blaming_its_protocol() {
        let config = Config::default();
        let error = config
            .resolve(Agent::Claude, Some("vllm"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("provider 'vllm' is turned off")
                && error.contains("alc config upsert vllm --enable --model <id>"),
            "{error}"
        );
        assert!(!error.contains("not compatible"), "{error}");
    }

    #[test]
    fn context_choice_round_trips_and_defaults_to_standard() {
        let provider: Provider = toml::from_str("kind = \"codex\"").unwrap();
        assert_eq!(provider.context, ContextChoice::Standard);
        let provider: Provider = toml::from_str("kind = \"codex\"\ncontext = \"max\"").unwrap();
        assert_eq!(provider.context, ContextChoice::Max);
        let text = toml::to_string(&Provider::for_kind(ProviderKind::Codex)).unwrap();
        assert!(
            !text.contains("context ="),
            "standard is the absent default: {text}"
        );
        assert_eq!("MAX".parse::<ContextChoice>().unwrap(), ContextChoice::Max);
        assert!("huge".parse::<ContextChoice>().is_err());
    }

    #[test]
    fn the_antigravity_kind_and_the_agy_agent_round_trip() {
        assert_eq!("agy".parse::<Agent>().unwrap(), Agent::Agy);
        assert_eq!("antigravity".parse::<Agent>().unwrap(), Agent::Agy);
        assert_eq!("antigravity-cli".parse::<Agent>().unwrap(), Agent::Agy);
        assert_eq!(Agent::Agy.as_str(), "agy");
        assert_eq!(Agent::Agy.default_provider(), "antigravity");
        assert_eq!(
            "antigravity".parse::<ProviderKind>().unwrap(),
            ProviderKind::Antigravity
        );
        assert_eq!(
            "agy".parse::<ProviderKind>().unwrap(),
            ProviderKind::Antigravity
        );
        assert_eq!(ProviderKind::Antigravity.as_str(), "antigravity");
        assert_eq!(Protocol::AntigravityNative.as_str(), "antigravity-native");
        let provider = Provider::for_kind(ProviderKind::Antigravity);
        assert_eq!(provider.model, "claude-opus-5-5-high");
        assert_eq!(provider.auth, AuthStyle::Native);
        assert_eq!(provider.protocol, Protocol::AntigravityNative);
        assert!(provider.base_url.is_none() && provider.api_key_env.is_none());
        assert!(Config::default().providers.contains_key("antigravity"));
    }

    #[test]
    fn agy_diagnostic_includes_bridged_api_providers() {
        let provider = Provider::for_kind(ProviderKind::Anthropic);
        assert!(provider.supports(Agent::Agy));
        assert!(Agent::Agy.requirement().contains("API"));
    }

    #[test]
    fn antigravity_is_agy_only_and_other_api_kinds_need_the_bridge_for_agy() {
        let antigravity = Provider::for_kind(ProviderKind::Antigravity);
        for agent in Agent::ALL {
            assert_eq!(antigravity.supports(agent), agent == Agent::Agy, "{agent}");
        }
        assert!(Provider::for_kind(ProviderKind::Codex).supports(Agent::Agy));
        for kind in ProviderKind::ALL
            .into_iter()
            .filter(|kind| !matches!(kind, ProviderKind::Antigravity | ProviderKind::Codex))
        {
            assert!(
                !Provider::for_kind(kind).supports_natively(Agent::Agy),
                "{kind}"
            );
        }
        let mut wrong = Provider::for_kind(ProviderKind::Openai);
        wrong.protocol = Protocol::AntigravityNative;
        assert!(
            !wrong.supports(Agent::Codex),
            "antigravity-native is meaningless off its kind"
        );
    }

    #[test]
    fn another_agent_is_refused_on_the_antigravity_profile_with_the_way_to_agy() {
        let config = Config::default();
        let error = config
            .resolve(Agent::Claude, Some("antigravity"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("only the Antigravity CLI may use"),
            "{error}"
        );
        assert!(error.contains("alc claude --with-agy"), "{error}");
        let error = config
            .resolve(Agent::Opencode, Some("antigravity"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("alc mcp agy"), "{error}");
        assert_eq!(
            config.resolve(Agent::Agy, Some("antigravity")).unwrap().0,
            "antigravity"
        );
        // A default saved by an older alc does not refuse the whole file;
        // the launch that would use it says why.
        let mut config = Config::default();
        config.defaults.set(Agent::Codex, "antigravity");
        config.validate().unwrap();
    }

    #[test]
    fn a_context_choice_is_allowed_on_codex_and_antigravity_only() {
        let mut config = Config::default();
        config.providers.get_mut("antigravity").unwrap().context = ContextChoice::Max;
        config.providers.get_mut("codex").unwrap().context = ContextChoice::Max;
        config.validate().unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Openrouter);
        provider.context = ContextChoice::Max;
        config.providers.insert("work".to_owned(), provider);
        let error = config.validate().unwrap_err().to_string();
        assert!(
            error.contains("work") && error.contains("codex or antigravity"),
            "{error}"
        );
    }

    #[test]
    fn a_config_from_before_the_antigravity_kind_names_the_command_that_adds_it() {
        let mut config = Config::default();
        config.providers.remove("antigravity");
        for requested in [None, Some("antigravity"), Some("agy")] {
            let error = config
                .resolve(Agent::Agy, requested)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("run `alc config upsert antigravity --kind antigravity`"),
                "{requested:?}: {error}"
            );
        }
        // Every agent now runs on that login, so another agent is sent to add
        // it too.
        let error = config
            .resolve(Agent::Claude, Some("antigravity"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("run `alc config upsert antigravity --kind antigravity`"),
            "{error}"
        );
    }

    #[test]
    fn a_missing_provider_says_how_to_add_it_or_what_there_is() {
        let mut config = Config::default();
        let error = |config: &Config, agent, name| {
            config.resolve(agent, Some(name)).unwrap_err().to_string()
        };
        assert!(error(&config, Agent::Claude, "deepseek").ends_with(
            "not found for claude; add it with `alc config upsert deepseek --kind deepseek`, \
                 then save its key with `alc config key deepseek`"
        ));
        assert!(
            error(&config, Agent::Claude, "llamacpp")
                .ends_with("add it with `alc config upsert llamacpp --kind llamacpp --model <id>`")
        );
        let list = "choose one of: anthropic, codex, ollama, openai, openrouter; \
                    or add one with `alc config`";
        assert!(error(&config, Agent::Claude, "opnai").ends_with(list));
        // These two sign in with an account.
        for login in ["codex", "anthropic"] {
            let provider = config.providers.remove(login).unwrap();
            assert!(
                error(&config, Agent::Claude, login).ends_with(&format!(
                    "add it with `alc config upsert {login} --kind {login}`"
                )),
                "{login}"
            );
            config.providers.insert(login.to_owned(), provider);
        }
        // Adding it would not help an agent that cannot use it.
        assert!(!error(&config, Agent::Gemini, "deepseek").contains("upsert"));
        // Nor is a command offered that would rewrite a profile of that name.
        config.providers.insert(
            "deepseek".to_owned(),
            Provider::for_kind(ProviderKind::Openrouter),
        );
        assert!(!error(&config, Agent::Claude, "DeepSeek").contains("upsert"));
    }

    #[test]
    fn a_starter_profile_an_earlier_release_saved_is_still_a_starter() {
        let earlier = |name: &str, model: &str| {
            let mut config = Config::default();
            config.providers.get_mut(name).unwrap().model = model.to_owned();
            config
        };
        // Nobody chose these: they are what `alc config init` wrote then.
        for model in ["anthropic/claude-sonnet-4.6", "anthropic/claude-sonnet-5.6"] {
            assert!(
                earlier("openrouter", model).is_idle_starter("openrouter", &[Agent::Claude]),
                "{model}"
            );
        }
        // A model the user chose makes the profile theirs.
        assert!(
            !earlier("openrouter", "openai/gpt-6.2-sol")
                .is_idle_starter("openrouter", &[Agent::Claude])
        );
        for model in ["gpt-5.6-terra", "gpt-6-sol", "gpt-6.1-sol", "gpt-6.2-sol"] {
            let config = earlier("openai", model);
            assert!(
                Config::came_with_alc("openai", &config.providers["openai"]),
                "{model}"
            );
        }
        // So does any other change beside an earlier model.
        let mut config = earlier("openai", "gpt-6.1-sol");
        config.providers.get_mut("openai").unwrap().base_url =
            Some("https://gateway.example/v1".into());
        assert!(!Config::came_with_alc(
            "openai",
            &config.providers["openai"]
        ));
        assert!(!Config::came_with_alc(
            "work",
            &Provider::for_kind(ProviderKind::Openai)
        ));
    }

    #[test]
    fn an_anthropic_address_of_the_vendor_goes_only_with_its_own_main_address() {
        const MAIN: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
        const SECOND: &str = "https://dashscope.aliyuncs.com/apps/anthropic";
        let preset = Provider::for_kind(ProviderKind::Alibaba);
        // Both addresses in the Beijing region, as the documentation gives them.
        let beijing = Provider {
            base_url: Some(MAIN.into()),
            anthropic_base_url: Some(SECOND.into()),
            ..preset.clone()
        };
        assert!(beijing.at_vendor_address());
        assert_eq!(beijing.effective_anthropic_base_url(), Some(SECOND));
        // Then `--base-url` alone takes it to a gateway: the gateway's key
        // must not follow Claude Code to Beijing.
        let moved = Provider {
            base_url: Some("https://gateway.example/v1".into()),
            ..beijing.clone()
        };
        assert_eq!(moved.own_anthropic_base_url(), None);
        assert_eq!(moved.effective_anthropic_base_url(), None);
        assert!(!moved.at_vendor_address());
        // Only the main address in Beijing: Singapore would refuse that key.
        let half = Provider {
            base_url: Some(MAIN.into()),
            ..preset.clone()
        };
        assert_eq!(half.own_anthropic_base_url(), None);
        // A workspace's own address is the user's and stays as given.
        let workspace = Provider {
            base_url: Some("https://ws-1.example/v1".into()),
            anthropic_base_url: Some("https://ws-1.example/anthropic".into()),
            ..preset
        };
        assert_eq!(
            workspace.own_anthropic_base_url(),
            Some("https://ws-1.example/anthropic")
        );
    }

    #[test]
    fn a_starter_profile_is_idle_until_something_relies_on_it() {
        let mut config = Config::default();
        assert!(config.is_idle_starter("openrouter", &[Agent::Claude]));
        assert!(!config.is_idle_starter("openrouter", &[Agent::Goose]));
        assert!(!config.is_idle_starter("nowhere", &[]));

        config.defaults.set(Agent::Claude, "openai");
        assert!(!config.is_idle_starter("openai", &[]));
        // Claude Code no longer starts on it.
        assert!(config.is_idle_starter("anthropic", &[Agent::Claude]));

        config.providers.get_mut("codex").unwrap().fallback = vec!["ollama".to_owned()];
        assert!(!config.is_idle_starter("ollama", &[]));
        // And the user changed this one.
        assert!(!config.is_idle_starter("codex", &[]));
    }

    #[test]
    fn the_docs_link_the_install_page_an_error_names() {
        let site = Path::new(env!("CARGO_MANIFEST_DIR")).join("website");
        for docs in ["docs", "i18n/zh-TW/docusaurus-plugin-content-docs/current"] {
            let page = fs::read_to_string(site.join(docs).join("agents.md")).unwrap();
            for agent in Agent::ALL {
                let link = format!("({})", agent.install_page());
                assert!(page.contains(&link), "{docs}: {agent}: {link}");
            }
        }
    }

    #[test]
    fn a_profile_named_antigravity_of_another_kind_is_not_offered_the_upsert_that_replaces_it() {
        // `upsert` on an existing name rewrites it for the new kind, so the
        // hint would cost a custom gateway its base URL and model.
        let mut config = Config::default();
        config.providers.insert(
            "antigravity".to_owned(),
            Provider::for_kind(ProviderKind::Openrouter),
        );
        for requested in ["agy", "ANTIGRAVITY"] {
            let error = config
                .resolve(Agent::Agy, Some(requested))
                .unwrap_err()
                .to_string();
            assert!(
                !error.contains("upsert antigravity"),
                "{requested}: {error}"
            );
            assert!(
                error.contains("was not found for agy; choose one of: anthropic, antigravity, "),
                "{requested}: {error}"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod secret_write_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A credential's temp file must not be capturable by a symlink planted
    /// at a predictable path. Without `O_NOFOLLOW` and an unguessable name,
    /// the secret lands in the attacker's file and the rename then leaves
    /// the real path pointing at it, catching every later read too.
    #[test]
    fn a_planted_symlink_cannot_capture_a_secret_write() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("captured");
        let secret_path = temp.path().join("token");
        std::os::unix::fs::symlink(&target, temp.path().join(".token.tmp")).unwrap();

        atomic_write(&secret_path, b"a-real-credential", true).unwrap();

        assert!(
            !target.exists(),
            "the secret was written through the symlink"
        );
        assert_eq!(
            fs::read_to_string(&secret_path).unwrap(),
            "a-real-credential"
        );
        assert!(!fs::symlink_metadata(&secret_path).unwrap().is_symlink());
    }

    #[test]
    fn a_secret_file_is_owner_only() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("token");
        atomic_write(&path, b"a-real-credential", true).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn a_secret_write_leaves_no_temp_file_behind() {
        let temp = tempfile::tempdir().unwrap();
        atomic_write(&temp.path().join("token"), b"a-real-credential", true).unwrap();
        let strays: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(strays.is_empty(), "left {} temp files", strays.len());
    }

    #[test]
    fn a_non_secret_write_still_replaces_an_existing_file() {
        // The predictable temp path is deliberately kept for config files:
        // it is what makes a crashed write recoverable by hand.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        atomic_write(&path, b"first", false).unwrap();
        atomic_write(&path, b"second", false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
    }

    fn with_fallback(name: &str, fallback: &[&str]) -> Config {
        let mut config = Config::default();
        config.providers.get_mut(name).unwrap().fallback =
            fallback.iter().map(|name| (*name).to_owned()).collect();
        config
    }

    #[test]
    fn a_fallback_list_round_trips_and_an_unused_one_is_never_written() {
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(!text.contains("fallback"), "{text}");
        let config = with_fallback("codex", &["openrouter", "ollama"]);
        config.validate().unwrap();
        let text = toml::to_string_pretty(&config).unwrap();
        let read: Config = toml::from_str(&text).unwrap();
        assert_eq!(read.providers["codex"].fallback, ["openrouter", "ollama"]);
    }

    #[test]
    fn a_fallback_that_does_not_exist_is_refused_by_name() {
        let error = with_fallback("codex", &["nowhere"])
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("'codex' falls back to 'nowhere'"), "{error}");
        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn a_fallback_cycle_or_self_reference_is_refused() {
        let error = with_fallback("codex", &["codex"])
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("lists itself"), "{error}");

        let mut config = with_fallback("codex", &["openrouter"]);
        config.providers.get_mut("openrouter").unwrap().fallback = vec!["codex".to_owned()];
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("form a cycle"), "{error}");
        assert!(
            error.contains("codex -> openrouter -> codex")
                || error.contains("openrouter -> codex -> openrouter"),
            "{error}"
        );

        let error = with_fallback("codex", &["openrouter", "openrouter"])
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("twice"), "{error}");
    }

    #[test]
    fn a_fallback_must_be_something_the_bridge_can_serve() {
        let error = with_fallback("codex", &["antigravity"])
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("agy's login is agy's alone"), "{error}");

        let mut config = with_fallback("codex", &["odd"]);
        let mut odd = Provider::for_kind(ProviderKind::Custom);
        odd.base_url = Some("https://example.invalid/v1".to_owned());
        odd.model = "m".to_owned();
        odd.protocol = Protocol::CodexNative;
        config.providers.insert("odd".to_owned(), odd);
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("cannot serve"), "{error}");

        // A Codex login and every API kind the starter config ships are fine,
        // and a turned-off fallback is not a reason to refuse the file.
        let mut config = with_fallback("openrouter", &["codex", "anthropic", "openai", "vllm"]);
        config.providers.get_mut("vllm").unwrap().model = "m".to_owned();
        config.validate().unwrap();
    }
}
