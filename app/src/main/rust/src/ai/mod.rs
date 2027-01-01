pub mod context_builder;
pub mod providers;

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ahash::AHashMap;
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

use crate::ai::context_builder::{
    build_diagnostic_context, system_prompt_for_mode, AnalysisMode, ContextBudget, FocusTarget,
};
use crate::ai::providers::{
    build_streaming_request, classify_network_error, extract_sse_delta, fetch_provider_models,
    ProviderConfig, ProviderModelsResponse,
};
use crate::db::open_readonly_at;
use crate::models::{AnalysisReport, EngineResult, RuntimeMemoryBudget, TraceSummary};

static TOKIO_RT: OnceLock<Option<Runtime>> = OnceLock::new();
static HTTP_CLIENT: OnceLock<Option<Client>> = OnceLock::new();
static NEXT_JOB_ID: AtomicI64 = AtomicI64::new(1);
static CANCEL_TOKENS: OnceLock<Mutex<AHashMap<i64, Arc<AtomicBool>>>> = OnceLock::new();

fn runtime() -> EngineResult<&'static Runtime> {
    let opt = TOKIO_RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(2)
            .thread_name_fn(|| {
                static NEXT_TOKIO_ID: AtomicUsize = AtomicUsize::new(1);
                format!("ptbf-tokio-{}", NEXT_TOKIO_ID.fetch_add(1, Ordering::Relaxed))
            })
            .on_thread_start(crate::models::set_background_thread_priority)
            .enable_all()
            .build()
            .ok()
    });
    opt.as_ref()
        .ok_or_else(|| crate::models::EngineError::Internal("Failed to initialize Tokio runtime".into()))
}

pub fn shared_client() -> EngineResult<&'static Client> {
    let opt = HTTP_CLIENT.get_or_init(|| {
        Client::builder()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(45))
            .http2_adaptive_window(true)
            .user_agent("PTBugFinder/1.0")
            .build()
            .ok()
    });
    opt.as_ref()
        .ok_or_else(|| crate::models::EngineError::Internal("Failed to initialize rustls HTTP client".into()))
}

fn cancel_map() -> &'static Mutex<AHashMap<i64, Arc<AtomicBool>>> {
    CANCEL_TOKENS.get_or_init(|| Mutex::new(AHashMap::new()))
}

pub fn register_job() -> (i64, Arc<AtomicBool>) {
    let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
    let flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = cancel_map().lock() {
        guard.insert(id, flag.clone());
    }
    (id, flag)
}

pub fn cancel_job(job_id: i64) {
    if let Ok(guard) = cancel_map().lock() {
        if let Some(flag) = guard.get(&job_id) {
            flag.store(true, Ordering::Release);
        }
    }
}

pub fn finish_job(job_id: i64) {
    if let Ok(mut guard) = cancel_map().lock() {
        guard.remove(&job_id);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiAnalysisRequest {
    pub provider: ProviderConfig,
    #[serde(default)]
    pub secondary_provider: Option<ProviderConfig>,
    #[serde(default)]
    pub mode: AnalysisMode,
    #[serde(default)]
    pub budget: ContextBudget,
    #[serde(default)]
    pub focus: FocusTarget,
}

/// Callback sink decoupling streaming AI transport from JNI thread attachment.
pub trait StreamSink: Send + Sync + 'static {
    fn on_chunk(&self, delta: &str);
    fn on_complete(&self, full_response: &str);
    fn on_error(&self, code: &str, message: &str);
}

pub fn fetch_models_blocking(provider_json: &str) -> ProviderModelsResponse {
    let cfg: ProviderConfig = match serde_json::from_str(provider_json) {
        Ok(c) => c,
        Err(e) => {
            return ProviderModelsResponse {
                provider_id: "unknown".into(),
                models: Vec::new(),
                source: "error".into(),
                error_code: Some("INVALID_PROVIDER_JSON".into()),
                error: Some(e.to_string()),
            };
        }
    };
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => {
            return ProviderModelsResponse {
                provider_id: cfg.id,
                models: Vec::new(),
                source: "error".into(),
                error_code: Some("RUNTIME_ERROR".into()),
                error: Some(e.to_string()),
            };
        }
    };
    let client = match shared_client() {
        Ok(c) => c,
        Err(e) => {
            return ProviderModelsResponse {
                provider_id: cfg.id,
                models: Vec::new(),
                source: "error".into(),
                error_code: Some("CLIENT_ERROR".into()),
                error: Some(e.to_string()),
            };
        }
    };
    rt.block_on(fetch_provider_models(client, &cfg))
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_ai_analysis(
    db_path: std::path::PathBuf,
    budget_cfg: RuntimeMemoryBudget,
    start_ts_ns: i64,
    end_ts_ns: i64,
    summary: Option<TraceSummary>,
    report: AnalysisReport,
    req: AiAnalysisRequest,
    sink: Arc<dyn StreamSink>,
) -> EngineResult<i64> {
    let rt = runtime()?;
    let client = shared_client()?.clone();
    let (job_id, cancel_flag) = register_job();

    rt.spawn(async move {
        let sys_prompt = system_prompt_for_mode(&req.mode);
        let is_second_opinion = matches!(req.mode, AnalysisMode::SecondOpinion);
        let req_budget = req.budget;
        let req_mode = req.mode;
        let req_focus = req.focus;

        let context_res = tokio::task::spawn_blocking(move || {
            let conn = open_readonly_at(&db_path, budget_cfg, start_ts_ns, end_ts_ns)?;
            build_diagnostic_context(
                &conn,
                summary.as_ref(),
                &report,
                req_budget,
                &req_mode,
                &req_focus,
            )
        })
        .await;

        let user_prompt = match context_res {
            Ok(Ok(ctx)) => ctx,
            Ok(Err(e)) => {
                sink.on_error("CONTEXT_BUILD_ERROR", &e.to_string());
                finish_job(job_id);
                return;
            }
            Err(e) => {
                sink.on_error("CONTEXT_JOIN_ERROR", &e.to_string());
                finish_job(job_id);
                return;
            }
        };

        if is_second_opinion {
            if let Some(second) = req.secondary_provider {
                let p1 = req.provider.clone();
                let c1 = client.clone();
                let c2 = client.clone();
                let cf1 = cancel_flag.clone();
                let cf2 = cancel_flag.clone();
                let up1 = user_prompt.clone();
                let up2 = user_prompt.clone();

                let (r1, r2) = tokio::join!(
                    stream_single_provider(&c1, &p1, sys_prompt, &up1, cf1, None),
                    stream_single_provider(&c2, &second, sys_prompt, &up2, cf2, None),
                );
                let mut merged = String::new();
                merged.push_str(&format!("## Model A — {} ({})\n\n", p1.display_name, p1.model_id));
                match r1 {
                    Ok(txt) => merged.push_str(&txt),
                    Err((code, msg)) => merged.push_str(&format!("**Error [{code}]**: {msg}")),
                }
                merged.push_str(&format!("\n\n---\n\n## Model B — {} ({})\n\n", second.display_name, second.model_id));
                match r2 {
                    Ok(txt) => merged.push_str(&txt),
                    Err((code, msg)) => merged.push_str(&format!("**Error [{code}]**: {msg}")),
                }
                sink.on_chunk(&merged);
                sink.on_complete(&merged);
                finish_job(job_id);
                return;
            }
        }

        match stream_single_provider(
            &client,
            &req.provider,
            sys_prompt,
            &user_prompt,
            cancel_flag,
            Some(sink.clone()),
        )
        .await
        {
            Ok(full) => sink.on_complete(&full),
            Err((code, msg)) => sink.on_error(&code, &msg),
        }
        finish_job(job_id);
    });

    Ok(job_id)
}

/// Streams a single provider response with exponential backoff retries on transient HTTP 429/5xx.
async fn stream_single_provider(
    client: &Client,
    config: &ProviderConfig,
    system_prompt: &str,
    user_prompt: &str,
    cancel: Arc<AtomicBool>,
    live_sink: Option<Arc<dyn StreamSink>>,
) -> Result<String, (String, String)> {
    let mut attempt = 0u32;
    let max_attempts = 3u32;
    let mut backoff_ms = 600u64;

    let response = loop {
        if cancel.load(Ordering::Acquire) {
            return Err(("CANCELLED".into(), "AI analysis cancelled by user.".into()));
        }
        attempt += 1;
        let req_builder = build_streaming_request(client, config, system_prompt, user_prompt)
            .map_err(|e| ("REQUEST_ERROR".to_string(), e.to_string()))?;

        match req_builder.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    break resp;
                }
                let transient = status.as_u16() == 429 || status.is_server_error();
                let body = resp.text().await.unwrap_or_default();
                if transient && attempt < max_attempts {
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = backoff_ms.saturating_mul(2);
                    continue;
                }
                return Err((
                    format!("HTTP_{}", status.as_u16()),
                    body.chars().take(400).collect(),
                ));
            }
            Err(err) => {
                let (code, message) = classify_network_error(&config.base_url, &err);
                if code == crate::ai::providers::LOCAL_NETWORK_PERMISSION_CODE {
                    return Err((code, message));
                }
                if attempt < max_attempts && (err.is_timeout() || err.is_connect()) {
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = backoff_ms.saturating_mul(2);
                    continue;
                }
                return Err((code, message));
            }
        }
    };

    let mut byte_stream = response.bytes_stream();
    let mut sse_buf = String::new();
    let mut full_text = String::new();

    while let Some(chunk_res) = byte_stream.next().await {
        if cancel.load(Ordering::Acquire) {
            return Err(("CANCELLED".into(), "AI analysis cancelled by user.".into()));
        }
        let bytes = chunk_res.map_err(|e| ("STREAM_ERROR".to_string(), e.to_string()))?;
        let text = String::from_utf8_lossy(&bytes);
        sse_buf.push_str(&text);

        while let Some(nl_pos) = sse_buf.find('\n') {
            let line = sse_buf[..nl_pos].trim_end_matches('\r').to_string();
            sse_buf.drain(..=nl_pos);

            if let Some(data_payload) = line.strip_prefix("data:") {
                if let Some(delta) = extract_sse_delta(config.protocol, data_payload) {
                    if let Some(ref sink) = live_sink {
                        sink.on_chunk(&delta);
                    }
                    full_text.push_str(&delta);
                }
            }
        }
    }

    // Handle trailing non-newline-terminated SSE frame.
    if let Some(data_payload) = sse_buf.trim().strip_prefix("data:") {
        if let Some(delta) = extract_sse_delta(config.protocol, data_payload) {
            if let Some(ref sink) = live_sink {
                sink.on_chunk(&delta);
            }
            full_text.push_str(&delta);
        }
    }

    Ok(full_text)
}
