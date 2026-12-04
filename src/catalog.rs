use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde_json::Value;

use crate::config::{
    Config, ModelKind, ModelOption, PrivacyMode, ProviderKind, fallback_model_options,
};
use crate::provider::{read_bounded_response_body, read_provider_error_body};

const MAX_MODEL_CATALOG_BYTES: usize = 16 * 1024 * 1024;

const OPENROUTER_ASSISTANT_MODELS: &[&str] = &[
    "moonshotai/kimi-k3",
    "openai/gpt-5.6-terra",
    "openai/gpt-5.5",
    "deepseek/deepseek-v4.1-flash",
    "z-ai/glm-5.3-flash",
];

const OPENROUTER_IMAGE_MODELS: &[&str] = &[
    "openai/gpt-image-2.5-sunburst",
    "google/gemini-3.1-flash-image",
];

pub struct ModelCatalog {
    pub models: Vec<ModelOption>,
    pub warnings: Vec<String>,
}

pub async fn discover(config: &Config) -> ModelCatalog {
    if config.provider_kind() == ProviderKind::Local {
        return ModelCatalog {
            models: vec![ModelOption {
                id: config.model.clone(),
                kind: ModelKind::Assistant,
            }],
            warnings: vec![
                "Local mode lists only FINN_MODEL because OpenAI-compatible model catalogs do not provide reliable tool-capability metadata. Change FINN_MODEL and restart Finn to use another local model."
                    .to_owned(),
            ],
        };
    }
    let client = match Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return ModelCatalog {
                models: fallback_models(config.privacy_mode),
                warnings: vec![format!("cannot initialize model discovery: {error}")],
            };
        }
    };

    let mut models = Vec::new();
    let mut warnings = Vec::new();
    match discover_models(&client, config).await {
        Ok(discovered) if !discovered.is_empty() => models.extend(discovered),
        Ok(_) => {
            warnings.push("OpenRouter returned no compatible models".to_owned());
            models = fallback_models(config.privacy_mode);
        }
        Err(error) => {
            warnings.push(format!("OpenRouter discovery failed: {error:#}"));
            models = fallback_models(config.privacy_mode);
        }
    }
    models.sort_by(|left, right| model_sort_key(left).cmp(&model_sort_key(right)));
    models.dedup();
    ModelCatalog { models, warnings }
}

async fn discover_models(client: &Client, config: &Config) -> Result<Vec<ModelOption>> {
    let privacy_filter = if config.privacy_mode == PrivacyMode::Strict {
        "&zdr=true"
    } else {
        ""
    };
    let url = format!(
        "{}/models?output_modalities=all{privacy_filter}",
        config.base_url.trim_end_matches('/')
    );
    let response = client
        .get(url)
        .bearer_auth(&config.api_key)
        .send()
        .await
        .context("cannot reach the OpenRouter models endpoint")?;
    let status = response.status();
    if !status.is_success() {
        let body = read_provider_error_body(response).await?;
        bail!("{status}: {}", body.chars().take(300).collect::<String>());
    }
    let body = read_bounded_response_body(
        response,
        MAX_MODEL_CATALOG_BYTES,
        "OpenRouter model catalog response",
    )
    .await?;
    let body = std::str::from_utf8(&body).context("model catalog response was not UTF-8")?;
    Ok(parse_models(body)?
        .into_iter()
        .filter(|model| {
            config.privacy_mode == PrivacyMode::Standard || model.kind == ModelKind::Assistant
        })
        .collect())
}

fn fallback_models(privacy_mode: PrivacyMode) -> Vec<ModelOption> {
    fallback_model_options()
        .into_iter()
        .filter(|model| privacy_mode == PrivacyMode::Standard || model.kind == ModelKind::Assistant)
        .collect()
}

fn parse_models(body: &str) -> Result<Vec<ModelOption>> {
    let response: Value =
        serde_json::from_str(body).context("model catalog returned invalid JSON")?;
    let data = response
        .get("data")
        .and_then(Value::as_array)
        .context("model catalog did not contain a data array")?;
    let models = data
        .iter()
        .filter_map(|model| {
            let id = model.get("id").and_then(Value::as_str)?;
            compatible_model(id, model).map(|kind| ModelOption {
                id: id.to_owned(),
                kind,
            })
        })
        .collect::<BTreeSet<_>>();
    Ok(models.into_iter().collect())
}

fn compatible_model(id: &str, model: &Value) -> Option<ModelKind> {
    let outputs = model
        .pointer("/architecture/output_modalities")
        .and_then(Value::as_array);
    let supports = |value: &str| {
        outputs.is_some_and(|items| items.iter().any(|item| item.as_str() == Some(value)))
    };
    if OPENROUTER_IMAGE_MODELS.contains(&id) && supports("image") {
        return Some(ModelKind::ImageGeneration);
    }
    let has_tools = model
        .get("supported_parameters")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some("tools")));
    (OPENROUTER_ASSISTANT_MODELS.contains(&id) && supports("text") && has_tools)
        .then_some(ModelKind::Assistant)
}

fn model_sort_key(model: &ModelOption) -> (u8, usize, &str) {
    let order = match model.kind {
        ModelKind::Assistant => OPENROUTER_ASSISTANT_MODELS,
        ModelKind::ImageGeneration => OPENROUTER_IMAGE_MODELS,
    };
    (
        match model.kind {
            ModelKind::Assistant => 0,
            ModelKind::ImageGeneration => 1,
        },
        order
            .iter()
            .position(|id| *id == model.id)
            .unwrap_or(usize::MAX),
        &model.id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_filters_provider_catalogs() {
        let openrouter = parse_models(
            r#"{"data":[
                {"id":"z-ai/glm-5.3-flash","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]},
                {"id":"moonshotai/kimi-k3","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]},
                {"id":"deepseek/deepseek-v4-pro","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]},
                {"id":"deepseek/deepseek-v4.1-flash","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]},
                {"id":"openai/gpt-image-2.5-sunburst","architecture":{"output_modalities":["image"]},"supported_parameters":[]},
                {"id":"google/gemini-3.1-flash-image","architecture":{"output_modalities":["image"]},"supported_parameters":[]},
                {"id":"openai/gpt-5.5","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]},
                {"id":"openai/gpt-5.6-terra","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]},
                {"id":"openai/gpt-5.6-sol","architecture":{"output_modalities":["text"]},"supported_parameters":["tools"]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(openrouter.len(), 7);
        assert!(openrouter.iter().any(|model| {
            model.id == "z-ai/glm-5.3-flash" && model.kind == ModelKind::Assistant
        }));
        assert!(openrouter.iter().any(|model| {
            model.id == "moonshotai/kimi-k3" && model.kind == ModelKind::Assistant
        }));
        assert!(!openrouter.iter().any(|model| {
            model.id == "deepseek/deepseek-v4-pro" || model.id == "deepseek/deepseek-v4-flash"
        }));
        assert!(openrouter.iter().any(|model| {
            model.id == "deepseek/deepseek-v4.1-flash" && model.kind == ModelKind::Assistant
        }));
        assert!(
            openrouter.iter().any(|model| {
                model.id == "openai/gpt-5.5" && model.kind == ModelKind::Assistant
            })
        );
        assert!(openrouter.iter().any(|model| {
            model.id == "openai/gpt-5.6-terra" && model.kind == ModelKind::Assistant
        }));
        assert!(openrouter.iter().any(|model| {
            model.id == "openai/gpt-image-2.5-sunburst" && model.kind == ModelKind::ImageGeneration
        }));
        assert!(openrouter.iter().any(|model| {
            model.id == "google/gemini-3.1-flash-image" && model.kind == ModelKind::ImageGeneration
        }));
        assert!(
            !openrouter
                .iter()
                .any(|model| model.id == "openai/gpt-5.6-sol")
        );
    }

    #[test]
    fn strict_fallback_catalog_excludes_image_generation() {
        let models = fallback_models(PrivacyMode::Strict);
        assert!(!models.is_empty());
        assert!(
            models
                .iter()
                .all(|model| model.kind == ModelKind::Assistant)
        );
        assert_eq!(
            fallback_models(PrivacyMode::Standard),
            fallback_model_options()
        );
    }

    #[tokio::test]
    async fn local_catalog_exposes_only_the_explicitly_attested_model() {
        let directory = tempfile::tempdir().unwrap();
        let config = Config {
            provider: ProviderKind::Local,
            api_key: String::new(),
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            model: "qwen3:8b".to_owned(),
            model_kind: ModelKind::Assistant,
            vision_model: None,
            reasoning_effort: "medium".to_owned(),
            privacy_mode: PrivacyMode::Strict,
            home: directory.path().to_path_buf(),
            data_dir: directory.path().join("data"),
        };
        let catalog = discover(&config).await;
        assert_eq!(
            catalog.models,
            vec![ModelOption {
                id: "qwen3:8b".to_owned(),
                kind: ModelKind::Assistant,
            }]
        );
        assert_eq!(catalog.warnings.len(), 1);
        assert!(catalog.warnings[0].contains("only FINN_MODEL"));
    }
}
