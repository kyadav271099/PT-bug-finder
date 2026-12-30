//! Multi-provider AI catalog, endpoint configuration, RFC1918 LAN detection
//! (for Android 17 `ACCESS_LOCAL_NETWORK`), request formatting, and live `/models` discovery.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::models::{EngineError, EngineResult};

pub const LOCAL_NETWORK_PERMISSION_CODE: &str = "LOCAL_NETWORK_PERMISSION_REQUIRED";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProtocol {
    GeminiNative,
    AnthropicNative,
    OpenAiCompatible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub display_name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub extra_headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub provider_id: String,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub is_free: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModelsResponse {
    pub provider_id: String,
    pub models: Vec<ModelInfo>,
    pub source: String,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Returns built-in presets for all major AI providers and local endpoints.
pub fn builtin_providers() -> Vec<ProviderConfig> {
    vec![
        ProviderConfig {
            id: "gemini".into(),
            display_name: "Google Gemini".into(),
            protocol: ProviderProtocol::GeminiNative,
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            api_key: String::new(),
            model_id: "gemini-2.5-pro".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "openai".into(),
            display_name: "OpenAI".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.openai.com/v1".into(),
            api_key: String::new(),
            model_id: "gpt-5".into(),
            temperature: Some(0.2),
            reasoning_effort: Some("medium".into()),
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "anthropic".into(),
            display_name: "Anthropic Claude".into(),
            protocol: ProviderProtocol::AnthropicNative,
            base_url: "https://api.anthropic.com/v1".into(),
            api_key: String::new(),
            model_id: "claude-sonnet-4-5".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "openrouter".into(),
            display_name: "OpenRouter (200+ Models)".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://openrouter.ai/api/v1".into(),
            api_key: String::new(),
            model_id: "deepseek/deepseek-r1".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: vec![("X-Title".into(), "PT bug finder".into())],
        },
        ProviderConfig {
            id: "deepseek".into(),
            display_name: "DeepSeek".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: String::new(),
            model_id: "deepseek-reasoner".into(),
            temperature: None,
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "groq".into(),
            display_name: "Groq".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.groq.com/openai/v1".into(),
            api_key: String::new(),
            model_id: "llama-3.3-70b-versatile".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "xai".into(),
            display_name: "xAI Grok".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.x.ai/v1".into(),
            api_key: String::new(),
            model_id: "grok-3".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "mistral".into(),
            display_name: "Mistral AI".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.mistral.ai/v1".into(),
            api_key: String::new(),
            model_id: "mistral-large-latest".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "together".into(),
            display_name: "Together AI".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.together.xyz/v1".into(),
            api_key: String::new(),
            model_id: "meta-llama/Llama-3.3-70B-Instruct-Turbo".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "fireworks".into(),
            display_name: "Fireworks AI".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.fireworks.ai/inference/v1".into(),
            api_key: String::new(),
            model_id: "accounts/fireworks/models/deepseek-r1".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(8192),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "perplexity".into(),
            display_name: "Perplexity".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://api.perplexity.ai".into(),
            api_key: String::new(),
            model_id: "sonar-pro".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(4096),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "local_ollama".into(),
            display_name: "Local Ollama / LAN".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "http://127.0.0.1:11434/v1".into(),
            api_key: String::new(),
            model_id: "qwen2.5-coder:14b".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(4096),
            extra_headers: Vec::new(),
        },
        ProviderConfig {
            id: "local_llamacpp".into(),
            display_name: "llama.cpp / LM Studio".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "http://127.0.0.1:8080/v1".into(),
            api_key: String::new(),
            model_id: "default".into(),
            temperature: Some(0.2),
            reasoning_effort: None,
            max_output_tokens: Some(4096),
            extra_headers: Vec::new(),
        },
    ]
}

/// Curated fallback models shown immediately when offline or before `/models` completes.
pub fn static_models_for_provider(provider_id: &str) -> Vec<ModelInfo> {
    let entries: &[(&str, &str, Option<u64>, bool)] = match provider_id {
        "gemini" => &[
            ("gemini-2.5-pro", "Gemini 2.5 Pro", Some(1_048_576), false),
            ("gemini-2.5-flash", "Gemini 2.5 Flash", Some(1_048_576), false),
            ("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite", Some(1_048_576), false),
        ],
        "openai" => &[
            ("gpt-5", "GPT-5", Some(400_000), false),
            ("gpt-4.1", "GPT-4.1", Some(1_048_576), false),
            ("o3", "o3", Some(200_000), false),
            ("o4-mini", "o4-mini", Some(200_000), false),
        ],
        "anthropic" => &[
            ("claude-opus-4-5", "Claude Opus 4.5", Some(200_000), false),
            ("claude-sonnet-4-5", "Claude Sonnet 4.5", Some(200_000), false),
            ("claude-haiku-4-5", "Claude Haiku 4.5", Some(200_000), false),
        ],
        "deepseek" => &[
            ("deepseek-reasoner", "DeepSeek Reasoner (R1)", Some(128_000), false),
            ("deepseek-chat", "DeepSeek Chat (V3)", Some(128_000), false),
        ],
        "groq" => &[
            ("llama-3.3-70b-versatile", "Llama 3.3 70B Versatile", Some(128_000), true),
            ("deepseek-r1-distill-llama-70b", "DeepSeek R1 Distill 70B", Some(128_000), true),
            ("qwen-qwq-32b", "Qwen QwQ 32B", Some(128_000), true),
        ],
        "xai" => &[
            ("grok-3", "Grok 3", Some(131_072), false),
            ("grok-3-mini", "Grok 3 Mini", Some(131_072), false),
        ],
        "mistral" => &[
            ("mistral-large-latest", "Mistral Large Latest", Some(128_000), false),
            ("codestral-latest", "Codestral Latest", Some(256_000), false),
        ],
        "openrouter" => &[
            ("deepseek/deepseek-r1", "DeepSeek R1", Some(128_000), false),
            ("qwen/qwen3-coder", "Qwen3 Coder", Some(262_144), false),
            ("google/gemini-2.5-pro", "Gemini 2.5 Pro", Some(1_048_576), false),
            ("anthropic/claude-sonnet-4-5", "Claude Sonnet 4.5", Some(200_000), false),
            ("meta-llama/llama-3.3-70b-instruct:free", "Llama 3.3 70B (Free)", Some(128_000), true),
        ],
        "together" => &[
            ("meta-llama/Llama-3.3-70B-Instruct-Turbo", "Llama 3.3 70B Turbo", Some(128_000), false),
            ("deepseek-ai/DeepSeek-R1", "DeepSeek R1", Some(128_000), false),
        ],
        "fireworks" => &[
            ("accounts/fireworks/models/deepseek-r1", "DeepSeek R1", Some(128_000), false),
            ("accounts/fireworks/models/llama-v3p3-70b-instruct", "Llama 3.3 70B", Some(128_000), false),
        ],
        "perplexity" => &[
            ("sonar-pro", "Sonar Pro", Some(200_000), false),
            ("sonar-reasoning-pro", "Sonar Reasoning Pro", Some(128_000), false),
        ],
        _ => &[],
    };

    entries
        .iter()
        .map(|&(id, name, ctx, is_free)| ModelInfo {
            id: id.to_string(),
            display_name: name.to_string(),
            provider_id: provider_id.to_string(),
            context_window: ctx,
            is_free,
        })
        .collect()
}

/// Returns `true` when `base_url` targets a private RFC1918 / link-local LAN host
/// (requiring `ACCESS_LOCAL_NETWORK` runtime permission on Android 17 / API 37),
/// and `false` for loopback (`127.0.0.1`, `localhost`, `::1`) or public Internet hosts.
pub fn is_lan_local_endpoint(base_url: &str) -> bool {
    let host = extract_host(base_url);
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    if host.ends_with(".local") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => is_rfc1918_or_link_local(v4),
        Ok(IpAddr::V6(v6)) => {
            if v6.is_loopback() {
                false
            } else {
                // Unique local address fc00::/7 or link-local fe80::/10
                let seg0 = v6.segments()[0];
                (seg0 & 0xFE00) == 0xFC00 || (seg0 & 0xFFC0) == 0xFE80
            }
        }
        Err(_) => false,
    }
}

fn is_rfc1918_or_link_local(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() {
        return false;
    }
    ip.is_private() || ip.is_link_local()
}

pub fn extract_host(url: &str) -> String {
    let without_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let authority = without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme);
    let without_auth = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if let Some(rest) = without_auth.strip_prefix('[') {
        rest.split(']').next().unwrap_or("").to_string()
    } else {
        without_auth.split(':').next().unwrap_or("").to_string()
    }
}

/// Inspects a `reqwest::Error` on LAN endpoints to surface clear Android 17 permission code.
pub fn classify_network_error(base_url: &str, err: &reqwest::Error) -> (String, String) {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    if is_lan_local_endpoint(base_url)
        && (err.is_connect()
            || lower.contains("permission denied")
            || lower.contains("operation not permitted")
            || lower.contains("eacces")
            || lower.contains("eperm")
            || lower.contains("unreachable"))
    {
        return (
            LOCAL_NETWORK_PERMISSION_CODE.to_string(),
            format!(
                "Android 17 blocked access to LAN endpoint '{base_url}'. Grant ACCESS_LOCAL_NETWORK permission and verify the local AI server is running. ({msg})"
            ),
        );
    }
    ("NETWORK_ERROR".to_string(), msg)
}

/// Discovers live models from the provider's `/models` endpoint, falling back to static catalog on failure.
pub async fn fetch_provider_models(
    client: &Client,
    config: &ProviderConfig,
) -> ProviderModelsResponse {
    let base = config.base_url.trim_end_matches('/');
    let url = match config.protocol {
        ProviderProtocol::GeminiNative => {
            if config.api_key.trim().is_empty() {
                return ProviderModelsResponse {
                    provider_id: config.id.clone(),
                    models: static_models_for_provider(&config.id),
                    source: "static_fallback".into(),
                    error_code: Some("MISSING_API_KEY".into()),
                    error: Some("Enter a Gemini API key to query live /models.".into()),
                };
            }
            format!("{base}/models?key={}", config.api_key.trim())
        }
        ProviderProtocol::AnthropicNative => format!("{base}/models"),
        ProviderProtocol::OpenAiCompatible => format!("{base}/models"),
    };

    let mut req = client.get(&url).timeout(Duration::from_secs(15));
    match config.protocol {
        ProviderProtocol::GeminiNative => {}
        ProviderProtocol::AnthropicNative => {
            if !config.api_key.trim().is_empty() {
                req = req.header("x-api-key", config.api_key.trim());
            }
            req = req.header("anthropic-version", "2023-06-01");
        }
        ProviderProtocol::OpenAiCompatible => {
            if !config.api_key.trim().is_empty() {
                req = req.bearer_auth(config.api_key.trim());
            }
        }
    }
    for (k, v) in &config.extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            let (code, message) = classify_network_error(&config.base_url, &err);
            return ProviderModelsResponse {
                provider_id: config.id.clone(),
                models: static_models_for_provider(&config.id),
                source: "static_fallback".into(),
                error_code: Some(code),
                error: Some(message),
            };
        }
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return ProviderModelsResponse {
            provider_id: config.id.clone(),
            models: static_models_for_provider(&config.id),
            source: "static_fallback".into(),
            error_code: Some(format!("HTTP_{}", status.as_u16())),
            error: Some(format!("Model discovery failed ({status}): {}", body.chars().take(240).collect::<String>())),
        };
    }

    let json: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            return ProviderModelsResponse {
                provider_id: config.id.clone(),
                models: static_models_for_provider(&config.id),
                source: "static_fallback".into(),
                error_code: Some("INVALID_JSON".into()),
                error: Some(err.to_string()),
            };
        }
    };

    let mut models = Vec::new();
    match config.protocol {
        ProviderProtocol::GeminiNative => {
            if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
                for m in arr {
                    let raw_name = m.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                    if id.is_empty() {
                        continue;
                    }
                    let methods = m
                        .get("supportedGenerationMethods")
                        .and_then(|v| v.as_array());
                    let supports_gen = methods
                        .map(|ms| {
                            ms.iter().any(|x| {
                                x.as_str() == Some("generateContent")
                                    || x.as_str() == Some("streamGenerateContent")
                            })
                        })
                        .unwrap_or(true);
                    if !supports_gen {
                        continue;
                    }
                    models.push(ModelInfo {
                        id: id.to_string(),
                        display_name: m
                            .get("displayName")
                            .and_then(|v| v.as_str())
                            .unwrap_or(id)
                            .to_string(),
                        provider_id: config.id.clone(),
                        context_window: m.get("inputTokenLimit").and_then(|v| v.as_u64()),
                        is_free: false,
                    });
                }
            }
        }
        ProviderProtocol::AnthropicNative | ProviderProtocol::OpenAiCompatible => {
            if let Some(arr) = json.get("data").and_then(|v| v.as_array()) {
                for m in arr {
                    let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if id.is_empty() {
                        continue;
                    }
                    let name = m
                        .get("display_name")
                        .or_else(|| m.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(id);
                    let ctx = m
                        .get("context_length")
                        .or_else(|| m.get("context_window"))
                        .and_then(|v| v.as_u64());
                    let is_free = id.contains(":free")
                        || m.get("pricing")
                            .and_then(|p| p.get("prompt"))
                            .and_then(|v| v.as_str())
                            .map(|s| s == "0" || s == "0.0")
                            .unwrap_or(false);
                    models.push(ModelInfo {
                        id: id.to_string(),
                        display_name: name.to_string(),
                        provider_id: config.id.clone(),
                        context_window: ctx,
                        is_free,
                    });
                }
            }
        }
    }

    if models.is_empty() {
        return ProviderModelsResponse {
            provider_id: config.id.clone(),
            models: static_models_for_provider(&config.id),
            source: "static_fallback".into(),
            error_code: None,
            error: None,
        };
    }

    models.sort_by(|a, b| a.id.cmp(&b.id));
    ProviderModelsResponse {
        provider_id: config.id.clone(),
        models,
        source: "live".into(),
        error_code: None,
        error: None,
    }
}

/// Builds the streaming HTTP request (URL + headers + JSON body) for any supported protocol.
pub fn build_streaming_request(
    client: &Client,
    config: &ProviderConfig,
    system_prompt: &str,
    user_prompt: &str,
) -> EngineResult<reqwest::RequestBuilder> {
    let base = config.base_url.trim_end_matches('/');
    let model = config.model_id.trim();
    if model.is_empty() {
        return Err(EngineError::InvalidQuery("Model ID is empty".into()));
    }
    let max_tokens = config.max_output_tokens.unwrap_or(8192).clamp(256, 65536);

    let mut req = match config.protocol {
        ProviderProtocol::GeminiNative => {
            if config.api_key.trim().is_empty() {
                return Err(EngineError::InvalidQuery("Gemini API key is required".into()));
            }
            let url = format!("{base}/models/{model}:streamGenerateContent?alt=sse&key={}", config.api_key.trim());
            let mut gen_cfg = serde_json::json!({
                "maxOutputTokens": max_tokens,
            });
            if let Some(temp) = config.temperature {
                gen_cfg["temperature"] = serde_json::json!(temp);
            }
            let body = serde_json::json!({
                "system_instruction": {
                    "parts": [{ "text": system_prompt }]
                },
                "contents": [{
                    "role": "user",
                    "parts": [{ "text": user_prompt }]
                }],
                "generationConfig": gen_cfg,
            });
            client.post(url).json(&body)
        }
        ProviderProtocol::AnthropicNative => {
            if config.api_key.trim().is_empty() {
                return Err(EngineError::InvalidQuery("Anthropic API key is required".into()));
            }
            let url = format!("{base}/messages");
            let mut body = serde_json::json!({
                "model": model,
                "max_tokens": max_tokens,
                "stream": true,
                "system": system_prompt,
                "messages": [{
                    "role": "user",
                    "content": user_prompt,
                }],
            });
            if let Some(temp) = config.temperature {
                body["temperature"] = serde_json::json!(temp);
            }
            client
                .post(url)
                .header("x-api-key", config.api_key.trim())
                .header("anthropic-version", "2023-06-01")
                .json(&body)
        }
        ProviderProtocol::OpenAiCompatible => {
            let url = format!("{base}/chat/completions");
            let mut body = serde_json::json!({
                "model": model,
                "stream": true,
                "max_tokens": max_tokens,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt },
                ],
            });
            if let Some(temp) = config.temperature {
                body["temperature"] = serde_json::json!(temp);
            }
            if let Some(ref effort) = config.reasoning_effort {
                if !effort.trim().is_empty() {
                    body["reasoning_effort"] = serde_json::json!(effort.trim());
                }
            }
            let mut b = client.post(url).json(&body);
            if !config.api_key.trim().is_empty() {
                b = b.bearer_auth(config.api_key.trim());
            }
            b
        }
    };

    req = req.header("Accept", "text/event-stream");
    for (k, v) in &config.extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    Ok(req)
}

/// Extracts a text delta from a single SSE `data:` JSON line according to provider protocol.
pub fn extract_sse_delta(protocol: ProviderProtocol, data_line: &str) -> Option<String> {
    let trimmed = data_line.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    match protocol {
        ProviderProtocol::GeminiNative => val
            .get("candidates")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty()),
        ProviderProtocol::AnthropicNative => {
            let etype = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if etype == "content_block_delta" {
                val.get("delta")
                    .and_then(|d| d.get("text"))
                    .and_then(|t| t.as_str())
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        }
        ProviderProtocol::OpenAiCompatible => {
            let delta = val
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("delta"))?;
            let text = delta
                .get("content")
                .and_then(|v| v.as_str())
                .or_else(|| delta.get("reasoning_content").and_then(|v| v.as_str()));
            text.map(|s| s.to_string()).filter(|s| !s.is_empty())
        }
    }
}
