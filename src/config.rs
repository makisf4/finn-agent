use std::env;
use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use reqwest::Url;

const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub(crate) const DEFAULT_MODEL: &str = "moonshotai/kimi-k3";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProviderKind {
    #[default]
    OpenRouter,
    Local,
}

impl ProviderKind {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openrouter" => Ok(Self::OpenRouter),
            "local" => Ok(Self::Local),
            _ => bail!("FINN_PROVIDER must be 'openrouter' or 'local'."),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Local => "local-openai-compatible",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct LocalCapabilities {
    vision: bool,
}

#[derive(Clone, Debug)]
struct ProviderConnection {
    api_key: String,
    base_url: String,
    local_capabilities: Option<LocalCapabilities>,
}

struct RuntimeSettings {
    provider: ProviderKind,
    connection: ProviderConnection,
    model: String,
    model_kind: ModelKind,
    vision_model: Option<String>,
    reasoning_effort: String,
    privacy_mode: PrivacyMode,
}

pub(crate) struct ConfigurationCheck {
    pub provider: ProviderKind,
    pub model: String,
    pub reasoning_effort: String,
    pub privacy_mode: PrivacyMode,
    pub credential_configured: bool,
}

/// Controls the data-handling constraints Finn sends with every model request.
///
/// Desktop builds always select `Strict`. The CLI may opt out explicitly with
/// `FINN_PRIVACY_MODE=standard` for providers or features that cannot satisfy
/// OpenRouter's zero-data-retention routing policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PrivacyMode {
    #[default]
    Strict,
    Standard,
}

impl PrivacyMode {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "strict" => Ok(Self::Strict),
            "standard" => Ok(Self::Standard),
            _ => bail!("FINN_PRIVACY_MODE must be 'strict' or 'standard'."),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Standard => "standard",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum ModelKind {
    #[default]
    Assistant,
    ImageGeneration,
}

impl ModelKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::ImageGeneration => "image generation",
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ModelOption {
    pub id: String,
    pub kind: ModelKind,
}

pub fn fallback_model_options() -> Vec<ModelOption> {
    [
        ("moonshotai/kimi-k3", ModelKind::Assistant),
        ("openai/gpt-5.6-terra", ModelKind::Assistant),
        ("openai/gpt-5.5", ModelKind::Assistant),
        ("deepseek/deepseek-v4.1-flash", ModelKind::Assistant),
        ("z-ai/glm-5.3-flash", ModelKind::Assistant),
        ("openai/gpt-image-2.5-sunburst", ModelKind::ImageGeneration),
        ("google/gemini-3.1-flash-image", ModelKind::ImageGeneration),
    ]
    .into_iter()
    .map(|(id, kind)| ModelOption {
        id: id.to_owned(),
        kind,
    })
    .collect()
}

pub fn model_kind_for_id(id: &str) -> ModelKind {
    fallback_model_options()
        .into_iter()
        .find(|model| model.id == id)
        .map(|model| model.kind)
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct Config {
    pub provider: ProviderKind,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub model_kind: ModelKind,
    pub vision_model: Option<String>,
    pub reasoning_effort: String,
    pub privacy_mode: PrivacyMode,
    pub home: PathBuf,
    pub data_dir: PathBuf,
}

impl Config {
    pub fn load() -> Result<Self> {
        let settings = runtime_settings(true)?;
        let home = crate::platform::home_dir()?;
        let data_dir = env::var_os("FINN_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::platform::data_dir(&home));

        Ok(Self {
            provider: settings.provider,
            api_key: settings.connection.api_key,
            base_url: settings.connection.base_url,
            model: settings.model,
            model_kind: settings.model_kind,
            vision_model: settings.vision_model,
            reasoning_effort: settings.reasoning_effort,
            privacy_mode: settings.privacy_mode,
            home,
            data_dir,
        })
    }

    pub fn switched(&self, model: &ModelOption) -> Self {
        let mut config = self.clone();
        config.model = model.id.clone();
        config.model_kind = model.kind;
        config
    }

    pub fn provider_kind(&self) -> ProviderKind {
        self.provider
    }

    pub fn provider_label(&self) -> &'static str {
        self.provider_kind().label()
    }

    pub(crate) fn desktop_openrouter(
        api_key: &str,
        model: &str,
        reasoning_effort: &str,
    ) -> Result<Self> {
        let connection = provider_connection(
            ProviderKind::OpenRouter,
            Some(api_key),
            None,
            None,
            None,
            None,
            true,
        )?;
        let model = selected_model(ProviderKind::OpenRouter, Some(model))?;
        if !model.contains('/')
            || model.chars().any(char::is_whitespace)
            || model_kind_for_id(&model) != ModelKind::Assistant
        {
            bail!("Choose an assistant model.");
        }
        if !matches!(
            reasoning_effort,
            "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            bail!("Choose a supported reasoning effort.");
        }
        let home = crate::platform::home_dir()?;
        Ok(Self {
            provider: ProviderKind::OpenRouter,
            api_key: connection.api_key,
            base_url: connection.base_url,
            model_kind: model_kind_for_id(&model),
            vision_model: Some(model.clone()),
            model,
            reasoning_effort: reasoning_effort.to_owned(),
            privacy_mode: PrivacyMode::Strict,
            data_dir: crate::platform::data_dir(&home),
            home,
        })
    }

    pub(crate) fn desktop_local(base_url: &str, model: &str, vision: bool) -> Result<Self> {
        let capabilities = if vision {
            "chat,streaming,tools,vision"
        } else {
            "chat,streaming,tools"
        };
        let connection = provider_connection(
            ProviderKind::Local,
            None,
            None,
            Some(base_url),
            None,
            Some(capabilities),
            true,
        )?;
        let model = selected_model(ProviderKind::Local, Some(model))?;
        let home = crate::platform::home_dir()?;
        Ok(Self {
            provider: ProviderKind::Local,
            api_key: connection.api_key,
            base_url: connection.base_url,
            model_kind: ModelKind::Assistant,
            vision_model: vision.then(|| model.clone()),
            model,
            // OpenAI-compatible local endpoints do not share OpenRouter's
            // reasoning configuration contract.
            reasoning_effort: "not_requested".to_owned(),
            privacy_mode: PrivacyMode::Strict,
            data_dir: crate::platform::data_dir(&home),
            home,
        })
    }
}

pub(crate) fn validate_for_check() -> Result<ConfigurationCheck> {
    let settings = runtime_settings(false)?;
    Ok(ConfigurationCheck {
        provider: settings.provider,
        model: settings.model,
        reasoning_effort: settings.reasoning_effort,
        privacy_mode: settings.privacy_mode,
        credential_configured: !settings.connection.api_key.is_empty(),
    })
}

fn runtime_settings(require_openrouter_key: bool) -> Result<RuntimeSettings> {
    let provider = ProviderKind::parse(
        &env::var("FINN_PROVIDER").unwrap_or_else(|_| "openrouter".to_owned()),
    )?;
    let connection = provider_connection(
        provider,
        env::var("OPENROUTER_API_KEY").ok().as_deref(),
        env::var("OPENROUTER_BASE_URL").ok().as_deref(),
        env::var("FINN_LOCAL_BASE_URL").ok().as_deref(),
        env::var("FINN_LOCAL_API_KEY").ok().as_deref(),
        env::var("FINN_LOCAL_CAPABILITIES").ok().as_deref(),
        require_openrouter_key,
    )?;
    let model = selected_model(provider, env::var("FINN_MODEL").ok().as_deref())?;
    let privacy_mode =
        PrivacyMode::parse(&env::var("FINN_PRIVACY_MODE").unwrap_or_else(|_| "strict".to_owned()))?;
    let vision_model = match connection.local_capabilities {
        Some(capabilities) => local_vision_model(
            &model,
            capabilities,
            env::var("FINN_VISION_MODEL").ok().as_deref(),
        )?,
        None => Some(env::var("FINN_VISION_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_owned())),
    };
    Ok(RuntimeSettings {
        provider,
        connection,
        model_kind: if provider == ProviderKind::Local {
            ModelKind::Assistant
        } else {
            model_kind_for_id(&model)
        },
        model,
        vision_model,
        reasoning_effort: env::var("FINN_REASONING").unwrap_or_else(|_| "medium".to_owned()),
        privacy_mode,
    })
}

fn local_vision_model(
    model: &str,
    capabilities: LocalCapabilities,
    configured_vision_model: Option<&str>,
) -> Result<Option<String>> {
    if let Some(configured) = configured_vision_model
        && configured.trim() != model
    {
        bail!(
            "FINN_VISION_MODEL cannot select a second model when FINN_PROVIDER=local. Local vision is pinned to the explicitly attested FINN_MODEL."
        );
    }
    Ok(capabilities.vision.then(|| model.to_owned()))
}

fn selected_model(provider: ProviderKind, configured: Option<&str>) -> Result<String> {
    let model = match (provider, configured) {
        (ProviderKind::OpenRouter, None) => DEFAULT_MODEL,
        (ProviderKind::Local, None) => {
            bail!("FINN_MODEL is required when FINN_PROVIDER=local.")
        }
        (_, Some(model)) => model.trim(),
    };
    if model.is_empty()
        || model.len() > 200
        || model.chars().any(|character| character.is_control())
    {
        bail!("FINN_MODEL must be a non-empty model ID of at most 200 characters.");
    }
    Ok(model.to_owned())
}

fn provider_connection(
    provider: ProviderKind,
    openrouter_api_key: Option<&str>,
    openrouter_base_url: Option<&str>,
    local_base_url: Option<&str>,
    local_api_key: Option<&str>,
    local_capabilities: Option<&str>,
    require_openrouter_key: bool,
) -> Result<ProviderConnection> {
    match provider {
        ProviderKind::OpenRouter => {
            let api_key = openrouter_api_key.unwrap_or_default().trim();
            if require_openrouter_key && api_key.is_empty() {
                bail!("OPENROUTER_API_KEY is empty.");
            }
            let base_url = validate_base_url(
                openrouter_base_url.unwrap_or(DEFAULT_OPENROUTER_BASE_URL),
                false,
            )?;
            Ok(ProviderConnection {
                api_key: api_key.to_owned(),
                base_url,
                local_capabilities: None,
            })
        }
        ProviderKind::Local => {
            let base_url = local_base_url.context(
                "FINN_LOCAL_BASE_URL is required when FINN_PROVIDER=local (for example http://127.0.0.1:11434/v1).",
            )?;
            let capabilities = parse_local_capabilities(local_capabilities.context(
                "FINN_LOCAL_CAPABILITIES is required; set it to chat,streaming,tools and add vision only when the selected local model supports image input.",
            )?)?;
            let api_key = local_api_key.unwrap_or_default().trim();
            if api_key.len() > 4096 || api_key.chars().any(char::is_control) {
                bail!("FINN_LOCAL_API_KEY must not exceed 4096 characters or contain controls.");
            }
            Ok(ProviderConnection {
                api_key: api_key.to_owned(),
                base_url: validate_base_url(base_url, true)?,
                local_capabilities: Some(capabilities),
            })
        }
    }
}

fn parse_local_capabilities(value: &str) -> Result<LocalCapabilities> {
    let mut capabilities = value
        .split(',')
        .map(str::trim)
        .filter(|capability| !capability.is_empty())
        .collect::<std::collections::BTreeSet<_>>();
    let unknown = capabilities
        .iter()
        .copied()
        .filter(|capability| !matches!(*capability, "chat" | "streaming" | "tools" | "vision"))
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        bail!(
            "FINN_LOCAL_CAPABILITIES contains unsupported values: {}.",
            unknown.join(", ")
        );
    }
    let missing = ["chat", "streaming", "tools"]
        .into_iter()
        .filter(|capability| !capabilities.contains(capability))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        bail!(
            "The selected local model must explicitly declare these Finn requirements in FINN_LOCAL_CAPABILITIES: {}.",
            missing.join(", ")
        );
    }
    Ok(LocalCapabilities {
        vision: capabilities.remove("vision"),
    })
}

fn validate_base_url(value: &str, require_loopback: bool) -> Result<String> {
    let mut url = Url::parse(value.trim()).context("provider base URL is invalid")?;
    if url.cannot_be_a_base() || url.host_str().is_none() {
        bail!("provider base URL must be an absolute HTTP(S) URL.");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("provider base URL must not contain embedded credentials.");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("provider base URL must not contain a query or fragment.");
    }
    let host = url.host_str().unwrap_or_default();
    let localhost = host.eq_ignore_ascii_case("localhost");
    let address_host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let loopback = localhost
        || address_host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if require_loopback && !loopback {
        bail!("FINN_LOCAL_BASE_URL must use a loopback host (127.0.0.0/8, [::1], or localhost).");
    }
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" => bail!("insecure HTTP provider URLs are allowed only on loopback hosts."),
        _ => bail!("provider base URL must use http or https."),
    }
    if localhost {
        url.set_host(Some("127.0.0.1"))
            .map_err(|_| anyhow::anyhow!("cannot normalize localhost provider URL"))?;
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_catalog_contains_assistant_and_image_models() {
        let models = fallback_model_options();
        assert_eq!(
            models.first().map(|model| model.id.as_str()),
            Some(DEFAULT_MODEL)
        );
        assert!(!models.contains(&ModelOption {
            id: "deepseek/deepseek-v4-pro".to_owned(),
            kind: ModelKind::Assistant,
        }));
        assert!(models.contains(&ModelOption {
            id: "openai/gpt-5.5".to_owned(),
            kind: ModelKind::Assistant,
        }));
        assert!(models.contains(&ModelOption {
            id: "openai/gpt-5.6-terra".to_owned(),
            kind: ModelKind::Assistant,
        }));
        assert!(models.contains(&ModelOption {
            id: "z-ai/glm-5.3-flash".to_owned(),
            kind: ModelKind::Assistant,
        }));
        assert!(models.contains(&ModelOption {
            id: "moonshotai/kimi-k3".to_owned(),
            kind: ModelKind::Assistant,
        }));
        assert!(models.contains(&ModelOption {
            id: "deepseek/deepseek-v4.1-flash".to_owned(),
            kind: ModelKind::Assistant,
        }));
        assert_eq!(
            model_kind_for_id("openai/gpt-image-2.5-sunburst"),
            ModelKind::ImageGeneration
        );
        assert_eq!(
            model_kind_for_id("google/gemini-3.1-flash-image"),
            ModelKind::ImageGeneration
        );
        assert_eq!(models.len(), 7);
    }

    #[test]
    fn privacy_mode_is_strict_by_default_and_requires_an_explicit_opt_out() {
        assert_eq!(PrivacyMode::default(), PrivacyMode::Strict);
        assert_eq!(PrivacyMode::parse("strict").unwrap(), PrivacyMode::Strict);
        assert_eq!(
            PrivacyMode::parse("STANDARD").unwrap(),
            PrivacyMode::Standard
        );
        assert!(PrivacyMode::parse("off").is_err());
    }

    #[test]
    fn local_provider_requires_an_explicit_model_and_tool_capabilities() {
        assert!(selected_model(ProviderKind::Local, None).is_err());
        assert_eq!(
            selected_model(ProviderKind::Local, Some("qwen3:8b")).unwrap(),
            "qwen3:8b"
        );
        let error = provider_connection(
            ProviderKind::Local,
            Some("must-not-be-used"),
            None,
            Some("http://127.0.0.1:11434/v1"),
            None,
            Some("chat,streaming"),
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("tools"));
        assert!(parse_local_capabilities("chat,streaming,tools,audio").is_err());

        let connection = provider_connection(
            ProviderKind::Local,
            Some("must-not-be-used"),
            None,
            Some("http://localhost:11434/v1/"),
            None,
            Some("tools,chat,streaming,vision"),
            true,
        )
        .unwrap();
        assert!(connection.api_key.is_empty());
        assert_eq!(connection.base_url, "http://127.0.0.1:11434/v1");
        assert!(connection.local_capabilities.unwrap().vision);
    }

    #[test]
    fn local_vision_is_pinned_to_the_explicitly_attested_model() {
        let vision = LocalCapabilities { vision: true };
        assert_eq!(
            local_vision_model("qwen3-vl:8b", vision, None).unwrap(),
            Some("qwen3-vl:8b".to_owned())
        );
        assert_eq!(
            local_vision_model("qwen3-vl:8b", vision, Some(" qwen3-vl:8b ")).unwrap(),
            Some("qwen3-vl:8b".to_owned())
        );
        assert!(local_vision_model("qwen3-vl:8b", vision, Some("other-model")).is_err());
        assert_eq!(
            local_vision_model("qwen3:8b", LocalCapabilities { vision: false }, None).unwrap(),
            None
        );
        assert!(
            local_vision_model(
                "qwen3:8b",
                LocalCapabilities { vision: false },
                Some("other-model")
            )
            .is_err()
        );
    }

    #[test]
    fn provider_urls_reject_insecure_remote_and_non_loopback_local_hosts() {
        assert!(validate_base_url("http://example.com/v1", false).is_err());
        assert!(validate_base_url("http://192.168.1.9:11434/v1", true).is_err());
        assert!(validate_base_url("https://example.com/v1", true).is_err());
        assert!(validate_base_url("https://example.com/v1", false).is_ok());
        assert!(validate_base_url("http://127.9.8.7:11434/v1", true).is_ok());
        assert!(validate_base_url("http://[::1]:8080/v1", true).is_ok());
        assert!(validate_base_url("http://user@127.0.0.1:8080/v1", true).is_err());
        assert!(validate_base_url("http://127.0.0.1:8080/v1?token=x", true).is_err());
    }

    #[test]
    fn openrouter_defaults_and_credentials_remain_required() {
        let connection = provider_connection(
            ProviderKind::OpenRouter,
            Some("secret"),
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(connection.api_key, "secret");
        assert_eq!(connection.base_url, DEFAULT_OPENROUTER_BASE_URL);
        assert!(connection.local_capabilities.is_none());
        assert!(
            provider_connection(ProviderKind::OpenRouter, None, None, None, None, None, true)
                .is_err()
        );
        let check = provider_connection(
            ProviderKind::OpenRouter,
            None,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
        assert!(check.api_key.is_empty());
    }
}
