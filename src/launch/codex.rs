//! The Codex login: where its `auth.json` and home are, and the model and
//! effort its own config prefers.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::helpers::home_dir;
use crate::config::{ContextChoice, Provider, ReasoningEffort};
use crate::model_catalog::ModelInfo;

pub(crate) fn resolve_codex_model(provider: &Provider) -> Result<String> {
    if !provider.model.trim().is_empty() {
        return Ok(normalize_codex_model(&provider.model));
    }

    if let Some(home) = codex_home_for(provider) {
        let profile_path = provider
            .codex_profile
            .as_deref()
            .filter(|profile| !profile.is_empty())
            .map(|profile| home.join(format!("{profile}.config.toml")));
        for path in profile_path.into_iter().chain([home.join("config.toml")]) {
            if let Some(model) = read_codex_preference(&path, "model")? {
                return Ok(normalize_codex_model(&model));
            }
        }
    }
    Ok("gpt-6.3-astra".to_owned())
}

pub(crate) fn normalize_codex_model(model: &str) -> String {
    // The OpenAI API exposes gpt-5.6 as a Sol alias, while the pinned bridge
    // accepts the explicit family member names.
    if model == "gpt-5.6" {
        "gpt-5.6-sol".to_owned()
    } else {
        model.to_owned()
    }
}

/// The window a Codex session is handed: the model's standard window, or
/// its maximum when the profile opted in and one larger is known.
pub fn codex_context_window(provider: &Provider, entry: &ModelInfo) -> u64 {
    match provider.context {
        ContextChoice::Standard => entry.context_window,
        ContextChoice::Max => entry.max_window(),
    }
}

pub(crate) fn resolve_codex_effort(provider: &Provider) -> Result<Option<ReasoningEffort>> {
    if let Some(effort) = provider.reasoning_effort {
        return Ok(Some(effort));
    }

    if let Some(home) = codex_home_for(provider) {
        let profile_path = provider
            .codex_profile
            .as_deref()
            .filter(|profile| !profile.is_empty())
            .map(|profile| home.join(format!("{profile}.config.toml")));
        for path in profile_path.into_iter().chain([home.join("config.toml")]) {
            if let Some(value) = read_codex_preference(&path, "model_reasoning_effort")? {
                let effort = match value.as_str() {
                    // alc intentionally presents low as its simplest choice.
                    "none" => ReasoningEffort::Low,
                    // `ultra` and `persistent` parse on their own now;
                    // whether either can actually be used depends on the
                    // transport, and that decision belongs at the bridge
                    // boundary rather than here.
                    _ => value.parse().with_context(|| {
                        format!(
                            "invalid model_reasoning_effort in {}; expected low, medium, high, xhigh, max, ultra, or persistent",
                            path.display()
                        )
                    })?,
                };
                return Ok(Some(effort));
            }
        }
    }
    Ok(None)
}

fn read_codex_preference(path: &Path, key: &str) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read Codex config {}", path.display()))?;
    let document: toml::Value = toml::from_str(&text)
        .with_context(|| format!("failed to parse Codex config {}", path.display()))?;
    Ok(document
        .get(key)
        .and_then(toml::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned))
}

pub(crate) fn codex_auth_file(provider: &Provider) -> Result<PathBuf> {
    resolve_codex_auth_file(
        provider.pinned_codex_home(),
        env::var_os("CCP_CODEX_AUTH_FILE"),
        env::var_os("CODEX_HOME"),
        home_dir(),
    )
}

/// The Codex `auth.json` for a catalog read that has no profile to ask -
/// `alc models`, `alc config`, `alc doctor`.
///
/// The same ladder as [`codex_auth_file`] minus the profile rung, because
/// there is no profile. `None` rather than an error: a machine with no
/// resolvable Codex home still gets a model list, it just gets it from the
/// models alc ships.
pub(crate) fn default_codex_auth_file() -> Option<PathBuf> {
    resolve_codex_auth_file(
        None,
        env::var_os("CCP_CODEX_AUTH_FILE"),
        env::var_os("CODEX_HOME"),
        home_dir(),
    )
    .ok()
}

/// The Codex home for those same profile-less reads, so the catalog can find
/// `models_cache.json` and learn which Codex release this machine is on.
pub(crate) fn default_codex_home() -> Option<PathBuf> {
    env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".codex")))
}

/// The login that writes `auth_file`, for a message.
///
/// A profile can keep its own Codex home, where a plain `codex login` does not
/// write. `CODEX_HOME` here says nothing: a background bridge may have been
/// started from another shell than the one the user will sign in from.
pub(crate) fn codex_login_command(auth_file: &Path) -> String {
    let usual = home_dir().map(|home| home.join(".codex"));
    match auth_file.parent() {
        Some(home)
            if usual.as_deref() != Some(home)
                && auth_file.file_name() == Some("auth.json".as_ref()) =>
        {
            format!("`codex login` with CODEX_HOME set to {}", home.display())
        }
        _ => "`codex login`".to_owned(),
    }
}

/// The Codex home this profile launches against.
///
/// The same ladder as [`codex_auth_file`] minus the one rung that names a
/// file rather than a directory, so the model and effort read out of
/// `config.toml` come from the account whose `auth.json` signs the requests.
pub(crate) fn codex_home_for(provider: &Provider) -> Option<PathBuf> {
    provider
        .pinned_codex_home()
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("CODEX_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| home_dir().map(|home| home.join(".codex")))
}

fn resolve_codex_auth_file(
    profile_home: Option<&str>,
    explicit: Option<OsString>,
    codex_home: Option<OsString>,
    user_home: Option<PathBuf>,
) -> Result<PathBuf> {
    // The profile wins over every environment variable: a `CODEX_HOME` left
    // in a shell profile must not quietly move the account a named profile
    // points at, which is the whole reason the field exists.
    if let Some(home) = profile_home {
        return Ok(PathBuf::from(home).join("auth.json"));
    }
    if let Some(path) = explicit.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(home) = codex_home.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home).join("auth.json"));
    }
    user_home
        .map(|home| home.join(".codex/auth.json"))
        .context("could not resolve the Codex auth path; set CODEX_HOME")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderKind;
    use crate::model_catalog::ModelCatalog;

    #[test]
    fn codex_auth_path_falls_back_to_the_platform_user_home() {
        let path =
            resolve_codex_auth_file(None, None, None, Some(PathBuf::from("user-home"))).unwrap();
        assert_eq!(path, PathBuf::from("user-home/.codex/auth.json"));

        let explicit = resolve_codex_auth_file(
            None,
            Some(OsString::from("selected-auth.json")),
            Some(OsString::from("ignored-codex-home")),
            Some(PathBuf::from("ignored-user-home")),
        )
        .unwrap();
        assert_eq!(explicit, PathBuf::from("selected-auth.json"));
    }

    /// Two Codex logins are two profiles, and the one a profile names has to
    /// win over whatever the shell exported - otherwise the account `alc
    /// usage` reports is not the account the session spends.
    #[test]
    fn a_profile_codex_home_outranks_every_environment_variable() {
        let path = resolve_codex_auth_file(
            Some("/work/codex"),
            Some(OsString::from("/shell/auth.json")),
            Some(OsString::from("/shell/codex")),
            Some(PathBuf::from("/home/ada")),
        )
        .unwrap();
        assert_eq!(path, PathBuf::from("/work/codex/auth.json"));
    }

    #[test]
    fn the_codex_home_a_profile_pins_is_where_its_model_preference_is_read() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "model = \"gpt-5.6-luna\"\n",
        )
        .unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.codex_home = Some(home.path().display().to_string());

        assert_eq!(codex_home_for(&provider).as_deref(), Some(home.path()));
        assert_eq!(resolve_codex_model(&provider).unwrap(), "gpt-5.6-luna");
    }

    /// Nothing names a model - not the profile, not the Codex config it
    /// reads - so a new session starts on GPT-6.3 Astra.
    #[test]
    fn a_codex_profile_that_names_no_model_starts_on_gpt_6_3_astra() {
        let home = tempfile::tempdir().unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.codex_home = Some(home.path().display().to_string());

        assert_eq!(resolve_codex_model(&provider).unwrap(), "gpt-6.3-astra");
    }

    #[test]
    fn a_codex_model_already_chosen_is_not_replaced_by_the_new_default() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "model = \"gpt-6-sol\"\n").unwrap();
        std::fs::write(
            home.path().join("work.config.toml"),
            "model = \"gpt-6-astra\"\n",
        )
        .unwrap();
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        provider.codex_home = Some(home.path().display().to_string());
        assert_eq!(resolve_codex_model(&provider).unwrap(), "gpt-6-sol");

        provider.codex_profile = Some("work".into());
        assert_eq!(resolve_codex_model(&provider).unwrap(), "gpt-6-astra");

        provider.model = "gpt-5.6-terra".into();
        assert_eq!(resolve_codex_model(&provider).unwrap(), "gpt-5.6-terra");
    }

    #[test]
    fn generic_gpt_56_alias_maps_to_bridge_supported_sol() {
        assert_eq!(normalize_codex_model("gpt-5.6"), "gpt-5.6-sol");
        assert_eq!(normalize_codex_model("gpt-5.6-terra"), "gpt-5.6-terra");
    }

    #[test]
    fn max_falls_back_to_standard_when_no_larger_window_is_known() {
        let mut provider = Provider::for_kind(ProviderKind::Codex);
        let mut entry = ModelCatalog::built_in().models[0].clone();
        entry.context_window = 500_000;
        entry.max_context_window = 872_000;
        assert_eq!(codex_context_window(&provider, &entry), 500_000);
        provider.context = ContextChoice::Max;
        assert_eq!(codex_context_window(&provider, &entry), 872_000);
        entry.max_context_window = 0;
        assert_eq!(codex_context_window(&provider, &entry), 500_000);
        entry.max_context_window = 100_000;
        assert_eq!(codex_context_window(&provider, &entry), 500_000);
    }
}
