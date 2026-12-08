//! Live model replies via Nebius Token Factory (OpenAI-compatible).
//!
//! The SIGIL-OS console chat (`POST /api/v1/chat`) uses this client when
//! a Nebius API key is configured. Without a key it never fabricates a
//! reply: the endpoint says plainly that live replies are not connected.
//!
//! # Configuration (environment)
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `NEBIUS_API_KEY` | *(none)* | **Required for live replies.** Set it in Render; never commit it. |
//! | `NEBIUS_BASE_URL` | `https://api.tokenfactory.nebius.com/v1` | Token Factory base URL (overridable; the older AI Studio URL is `https://api.studio.nebius.com/v1`). |
//! | `NEBIUS_MODEL` | `Qwen/Qwen3-235B-A22B-Instruct-2507` | Model id sent to the API. |
//! | `NEBIUS_SPEND_CAP_USD` | `5.00` | Stop calling the model once tracked spend reaches this many USD. |
//! | `NEBIUS_INPUT_PRICE_PER_M` | `0.20` | USD per 1M input tokens (verified Dec 8, 2026). |
//! | `NEBIUS_OUTPUT_PRICE_PER_M` | `0.60` | USD per 1M output tokens (verified Dec 8, 2026). |
//! | `NEBIUS_USAGE_FILE` | `data/nebius-usage.json` | JSON file tracking cumulative spend. |
//!
//! # Spend cap — a guard, not a billing guarantee
//!
//! Tracked spend lives in a local JSON file. Render Free storage is
//! ephemeral: a service restart, redeploy, or disk reset wipes the file
//! and resets tracked spend to $0. The cap therefore guards runaway
//! calls within one service lifetime; it does not cap Nebius-side
//! billing. The hard control is Nebius-side billing/credits. Two
//! simultaneous chat requests can also race on the ledger file; at this
//! console's traffic that is accepted, and the cap is still checked
//! before every call.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default Nebius Token Factory base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.tokenfactory.nebius.com/v1";
/// Default model. Price verified Dec 8, 2026: $0.20 in / $0.60 out per 1M.
/// If Nebius retires this model, set `NEBIUS_MODEL` to a current one.
pub const DEFAULT_MODEL: &str = "Qwen/Qwen3-235B-A22B-Instruct-2507";
/// Default spend cap in USD (approved by the owner, Dec 8, 2026).
pub const DEFAULT_SPEND_CAP_USD: f64 = 5.0;
/// Default input price, USD per 1M tokens.
pub const DEFAULT_INPUT_PRICE_PER_M: f64 = 0.20;
/// Default output price, USD per 1M tokens.
pub const DEFAULT_OUTPUT_PRICE_PER_M: f64 = 0.60;
/// Default spend-ledger path, relative to the service working directory.
pub const DEFAULT_USAGE_FILE: &str = "data/nebius-usage.json";
/// Per-request timeout. Render Free cold starts plus model latency.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// System prompt for console chat: everyday, chat-first, plain language.
pub const SYSTEM_PROMPT: &str = "You are the chat assistant built into SIGIL-OS, an everyday chat-first assistant for SIGIL-OS. Answer concisely, in plain language. When asked for one sentence, answer in exactly one sentence.";

/// Configuration for the Nebius client, read from the environment.
#[derive(Debug, Clone)]
pub struct NebiusConfig {
    /// API key. Never logged.
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub spend_cap_usd: f64,
    pub input_price_per_m: f64,
    pub output_price_per_m: f64,
    pub usage_file: PathBuf,
}

fn env_or(get: &dyn Fn(&str) -> Option<String>, name: &str, default: &str) -> String {
    match get(name) {
        Some(v) if !v.trim().is_empty() => v,
        _ => default.to_string(),
    }
}

fn env_f64(get: &dyn Fn(&str) -> Option<String>, name: &str, default: f64) -> f64 {
    match get(name).and_then(|v| v.trim().parse::<f64>().ok()) {
        Some(v) if v.is_finite() && v >= 0.0 => v,
        _ => default,
    }
}

impl NebiusConfig {
    /// Build from a lookup function. Returns `None` when
    /// `NEBIUS_API_KEY` is unset or empty — live replies stay off.
    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get_ref = &get as &dyn Fn(&str) -> Option<String>;
        let api_key = match get("NEBIUS_API_KEY") {
            Some(k) if !k.trim().is_empty() => k,
            _ => return None,
        };
        let cap = env_f64(get_ref, "NEBIUS_SPEND_CAP_USD", DEFAULT_SPEND_CAP_USD);
        Some(Self {
            api_key,
            base_url: env_or(get_ref, "NEBIUS_BASE_URL", DEFAULT_BASE_URL),
            model: env_or(get_ref, "NEBIUS_MODEL", DEFAULT_MODEL),
            // A zero or negative cap would block every call; fall back.
            spend_cap_usd: if cap > 0.0 {
                cap
            } else {
                DEFAULT_SPEND_CAP_USD
            },
            input_price_per_m: env_f64(
                get_ref,
                "NEBIUS_INPUT_PRICE_PER_M",
                DEFAULT_INPUT_PRICE_PER_M,
            ),
            output_price_per_m: env_f64(
                get_ref,
                "NEBIUS_OUTPUT_PRICE_PER_M",
                DEFAULT_OUTPUT_PRICE_PER_M,
            ),
            usage_file: PathBuf::from(env_or(get_ref, "NEBIUS_USAGE_FILE", DEFAULT_USAGE_FILE)),
        })
    }

    /// Build from the process environment.
    pub fn from_env() -> Option<Self> {
        Self::from_env_with(|name| std::env::var(name).ok())
    }
}

/// Cost of one call in USD, from token usage and per-1M prices.
pub fn cost_usd(
    prompt_tokens: u32,
    completion_tokens: u32,
    input_price_per_m: f64,
    output_price_per_m: f64,
) -> f64 {
    (prompt_tokens as f64 / 1_000_000.0) * input_price_per_m
        + (completion_tokens as f64 / 1_000_000.0) * output_price_per_m
}

/// Cumulative spend tracked in the JSON ledger file.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SpendLedger {
    #[serde(default)]
    pub total_spent_usd: f64,
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub total_prompt_tokens: u64,
    #[serde(default)]
    pub total_completion_tokens: u64,
    #[serde(default)]
    pub model: String,
}

impl SpendLedger {
    /// Load the ledger. A missing or unreadable file means "no spend
    /// tracked yet" and yields a zeroed ledger (with a warning when the
    /// file exists but cannot be parsed).
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(contents) => match serde_json::from_str::<SpendLedger>(&contents) {
                Ok(ledger) => ledger,
                Err(e) => {
                    tracing::warn!(
                        "Nebius spend ledger at {} is unreadable ({}); starting from $0",
                        path.display(),
                        e
                    );
                    Self::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!(
                    "Nebius spend ledger at {} could not be read ({}); starting from $0",
                    path.display(),
                    e
                );
                Self::default()
            }
        }
    }

    /// Persist the ledger, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let contents = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, contents)
    }

    /// Record one call's usage and cost.
    pub fn record(&mut self, model: &str, prompt_tokens: u32, completion_tokens: u32, cost: f64) {
        self.total_spent_usd += cost;
        self.calls += 1;
        self.total_prompt_tokens += prompt_tokens as u64;
        self.total_completion_tokens += completion_tokens as u64;
        self.model = model.to_string();
    }
}

/// What went wrong generating a live reply. The handler turns these into
/// plain user-facing messages; no variant ever carries a fabricated reply.
#[derive(Debug, thiserror::Error)]
pub enum NebiusError {
    #[error("spend cap reached: spent ${spent:.2} of ${cap:.2}")]
    CapReached { spent: f64, cap: f64 },
    #[error("request to Nebius failed: {0}")]
    RequestFailed(#[from] reqwest::Error),
    #[error("Nebius returned HTTP {0}")]
    BadStatus(u16),
    #[error("Nebius returned an unusable response: {0}")]
    BadResponse(String),
}

/// A successful live reply with its usage and cost.
#[derive(Debug, Clone)]
pub struct GeneratedReply {
    pub text: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub cost_usd: f64,
    pub total_spent_usd: f64,
}

#[derive(Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    max_tokens: u32,
    temperature: f32,
}

#[derive(Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    message: Option<ResponseMessage>,
}

#[derive(Deserialize)]
struct ResponseMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
}

/// OpenAI-compatible chat client for Nebius Token Factory.
#[derive(Debug, Clone)]
pub struct NebiusClient {
    config: NebiusConfig,
    http: reqwest::Client,
}

impl NebiusClient {
    /// Build from an explicit config.
    pub fn from_config(config: NebiusConfig) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self { config, http })
    }

    /// Build from the process environment. `None` when no API key is set.
    pub fn from_env() -> Option<Self> {
        NebiusConfig::from_env().and_then(|c| Self::from_config(c).ok())
    }

    /// Configured model id.
    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// Configured spend cap in USD.
    pub fn spend_cap_usd(&self) -> f64 {
        self.config.spend_cap_usd
    }

    /// Generate one live reply. Checks the spend cap before calling, and
    /// records usage + cost in the ledger afterwards. Never returns a
    /// fabricated reply: every failure is a `NebiusError`.
    pub async fn generate(
        &self,
        prompt: &str,
        max_tokens: u32,
        temperature: f32,
    ) -> Result<GeneratedReply, NebiusError> {
        let mut ledger = SpendLedger::load(&self.config.usage_file);
        if ledger.total_spent_usd >= self.config.spend_cap_usd {
            return Err(NebiusError::CapReached {
                spent: ledger.total_spent_usd,
                cap: self.config.spend_cap_usd,
            });
        }

        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let request = ChatCompletionRequest {
            model: self.config.model.clone(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: SYSTEM_PROMPT.to_string(),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: prompt.to_string(),
                },
            ],
            max_tokens,
            temperature,
        };

        let response = self
            .http
            .post(&url)
            .bearer_auth(&self.config.api_key)
            .json(&request)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(NebiusError::BadStatus(response.status().as_u16()));
        }
        let body: ChatCompletionResponse = response
            .json()
            .await
            .map_err(|e| NebiusError::BadResponse(e.to_string()))?;

        let text = body
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message)
            .and_then(|m| m.content)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| NebiusError::BadResponse("no content in choices".to_string()))?;

        let usage = body.usage.unwrap_or(Usage {
            prompt_tokens: 0,
            completion_tokens: 0,
        });
        let cost = cost_usd(
            usage.prompt_tokens,
            usage.completion_tokens,
            self.config.input_price_per_m,
            self.config.output_price_per_m,
        );
        ledger.record(
            &self.config.model,
            usage.prompt_tokens,
            usage.completion_tokens,
            cost,
        );
        // A ledger write failure is logged loudly but does not block the
        // reply: the cap is a guard, not a billing guarantee (see docs).
        if let Err(e) = ledger.save(&self.config.usage_file) {
            tracing::error!(
                "Nebius spend ledger could not be saved to {} ({}); tracked spend may under-report",
                self.config.usage_file.display(),
                e
            );
        }

        Ok(GeneratedReply {
            text,
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cost_usd: cost,
            total_spent_usd: ledger.total_spent_usd,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn config_with(map: HashMap<String, String>) -> Option<NebiusConfig> {
        NebiusConfig::from_env_with(move |name| map.get(name).cloned())
    }

    fn base_map() -> HashMap<String, String> {
        HashMap::from([(
            "NEBIUS_API_KEY".to_string(),
            "test-key-never-real".to_string(),
        )])
    }

    #[test]
    fn test_cost_computation() {
        // 1,000,000 prompt @ $0.20 + 500,000 completion @ $0.60 = $0.50.
        let cost = cost_usd(1_000_000, 500_000, 0.20, 0.60);
        assert!((cost - 0.50).abs() < 1e-9, "expected $0.50, got ${cost}");
        // Zero usage costs zero.
        assert_eq!(cost_usd(0, 0, 0.20, 0.60), 0.0);
        // A typical short chat call is a fraction of a cent.
        let small = cost_usd(120, 60, 0.20, 0.60);
        assert!(small > 0.0 && small < 0.001, "small call cost: ${small}");
    }

    #[test]
    fn test_config_missing_key_returns_none() {
        let empty: HashMap<String, String> = HashMap::new();
        assert!(config_with(empty).is_none());

        let mut blank = base_map();
        blank.insert("NEBIUS_API_KEY".to_string(), "   ".to_string());
        assert!(config_with(blank).is_none());
    }

    #[test]
    fn test_config_defaults_and_overrides() {
        let config = config_with(base_map()).unwrap();
        assert_eq!(config.base_url, DEFAULT_BASE_URL);
        assert_eq!(config.model, DEFAULT_MODEL);
        assert_eq!(config.spend_cap_usd, DEFAULT_SPEND_CAP_USD);
        assert_eq!(config.input_price_per_m, DEFAULT_INPUT_PRICE_PER_M);
        assert_eq!(config.output_price_per_m, DEFAULT_OUTPUT_PRICE_PER_M);
        assert_eq!(config.usage_file, PathBuf::from(DEFAULT_USAGE_FILE));

        let mut map = base_map();
        map.insert(
            "NEBIUS_BASE_URL".to_string(),
            "https://example.invalid/v1".to_string(),
        );
        map.insert("NEBIUS_MODEL".to_string(), "Some/Other-Model".to_string());
        map.insert("NEBIUS_SPEND_CAP_USD".to_string(), "2.50".to_string());
        map.insert(
            "NEBIUS_USAGE_FILE".to_string(),
            "/tmp/ledger.json".to_string(),
        );
        let config = config_with(map).unwrap();
        assert_eq!(config.base_url, "https://example.invalid/v1");
        assert_eq!(config.model, "Some/Other-Model");
        assert_eq!(config.spend_cap_usd, 2.50);
        assert_eq!(config.usage_file, PathBuf::from("/tmp/ledger.json"));

        // Invalid numbers fall back to defaults instead of failing.
        let mut bad = base_map();
        bad.insert(
            "NEBIUS_SPEND_CAP_USD".to_string(),
            "not-a-number".to_string(),
        );
        bad.insert("NEBIUS_INPUT_PRICE_PER_M".to_string(), "-1".to_string());
        let config = config_with(bad).unwrap();
        assert_eq!(config.spend_cap_usd, DEFAULT_SPEND_CAP_USD);
        assert_eq!(config.input_price_per_m, DEFAULT_INPUT_PRICE_PER_M);
    }

    #[test]
    fn test_ledger_round_trip_missing_and_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");

        // Missing file => zeroed ledger.
        let loaded = SpendLedger::load(&path);
        assert_eq!(loaded, SpendLedger::default());

        let mut ledger = SpendLedger::default();
        ledger.record("Qwen/Qwen3-235B-A22B-Instruct-2507", 1_000, 500, 0.0005);
        ledger.save(&path).unwrap();
        assert_eq!(SpendLedger::load(&path), ledger);

        // Corrupt file => zeroed ledger, not a crash.
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(SpendLedger::load(&path), SpendLedger::default());
    }

    #[test]
    fn test_ledger_record_accumulates() {
        let mut ledger = SpendLedger::default();
        ledger.record("model-a", 100, 50, 0.00005);
        ledger.record("model-a", 200, 50, 0.00007);
        assert_eq!(ledger.calls, 2);
        assert_eq!(ledger.total_prompt_tokens, 300);
        assert_eq!(ledger.total_completion_tokens, 100);
        assert!((ledger.total_spent_usd - 0.00012).abs() < 1e-9);
    }

    /// Tiny mock Nebius server: serves a canned OpenAI-shaped reply and
    /// counts how many requests hit it.
    async fn run_mock(
        hits: Arc<AtomicUsize>,
        status: axum::http::StatusCode,
        body: serde_json::Value,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |axum::Json(_v): axum::Json<serde_json::Value>| {
                let hits = hits.clone();
                let body = body.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (status, axum::Json(body))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/v1"), handle)
    }

    fn canned_reply() -> serde_json::Value {
        serde_json::json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "created": 1_700_000_000,
            "model": "Qwen/Qwen3-235B-A22B-Instruct-2507",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "SIGIL-OS is a Post-AI operating system where every cognitive act is warranted, reversible, and auditable."
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 60, "total_tokens": 180 }
        })
    }

    fn client_for(base_url: &str, usage_file: &Path) -> NebiusClient {
        let config = NebiusConfig {
            api_key: "test-key-never-real".to_string(),
            base_url: base_url.to_string(),
            model: DEFAULT_MODEL.to_string(),
            spend_cap_usd: DEFAULT_SPEND_CAP_USD,
            input_price_per_m: DEFAULT_INPUT_PRICE_PER_M,
            output_price_per_m: DEFAULT_OUTPUT_PRICE_PER_M,
            usage_file: usage_file.to_path_buf(),
        };
        NebiusClient::from_config(config).unwrap()
    }

    #[tokio::test]
    async fn test_generate_parses_reply_and_records_spend() {
        let hits = Arc::new(AtomicUsize::new(0));
        let (base_url, _handle) =
            run_mock(hits.clone(), axum::http::StatusCode::OK, canned_reply()).await;
        let dir = tempfile::tempdir().unwrap();
        let usage_file = dir.path().join("usage.json");
        let client = client_for(&base_url, &usage_file);

        let reply = client
            .generate("Explain what SIGIL-OS does in one sentence", 1024, 0.0)
            .await
            .unwrap();

        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(reply
            .text
            .contains("SIGIL-OS is a Post-AI operating system"));
        assert!(!reply.text.contains("I received your message"));
        assert_eq!(reply.prompt_tokens, 120);
        assert_eq!(reply.completion_tokens, 60);
        let expected_cost = cost_usd(120, 60, 0.20, 0.60);
        assert!((reply.cost_usd - expected_cost).abs() < 1e-12);
        assert!((reply.total_spent_usd - expected_cost).abs() < 1e-12);

        let ledger = SpendLedger::load(&usage_file);
        assert_eq!(ledger.calls, 1);
        assert_eq!(ledger.total_prompt_tokens, 120);
        assert_eq!(ledger.total_completion_tokens, 60);
        assert!((ledger.total_spent_usd - expected_cost).abs() < 1e-12);
        assert_eq!(ledger.model, DEFAULT_MODEL);
    }

    #[tokio::test]
    async fn test_cap_reached_makes_no_http_call() {
        let hits = Arc::new(AtomicUsize::new(0));
        let (base_url, _handle) =
            run_mock(hits.clone(), axum::http::StatusCode::OK, canned_reply()).await;
        let dir = tempfile::tempdir().unwrap();
        let usage_file = dir.path().join("usage.json");

        // Pre-seed the ledger at the cap.
        let mut ledger = SpendLedger::default();
        ledger.record(DEFAULT_MODEL, 1_000_000, 1_000_000, 5.00);
        ledger.save(&usage_file).unwrap();

        let client = client_for(&base_url, &usage_file);
        let err = client.generate("hello", 1024, 0.0).await.unwrap_err();

        assert!(matches!(err, NebiusError::CapReached { .. }));
        if let NebiusError::CapReached { spent, cap } = err {
            assert!((spent - 5.00).abs() < 1e-9);
            assert_eq!(cap, DEFAULT_SPEND_CAP_USD);
        }
        // The mock was never hit: no request, no spend.
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(SpendLedger::load(&usage_file).calls, 1);
    }

    #[tokio::test]
    async fn test_non_2xx_is_an_error_and_records_nothing() {
        let hits = Arc::new(AtomicUsize::new(0));
        let (base_url, _handle) = run_mock(
            hits.clone(),
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": {"message": "bad key", "type": "auth"}}),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let usage_file = dir.path().join("usage.json");
        let client = client_for(&base_url, &usage_file);

        let err = client.generate("hello", 1024, 0.0).await.unwrap_err();
        assert!(matches!(err, NebiusError::BadStatus(401)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        // No ledger file was created: nothing was spent.
        assert!(!usage_file.exists());
    }

    #[tokio::test]
    async fn test_empty_choices_is_an_error() {
        let hits = Arc::new(AtomicUsize::new(0));
        let (base_url, _handle) = run_mock(
            hits.clone(),
            axum::http::StatusCode::OK,
            serde_json::json!({"choices": [], "usage": {"prompt_tokens": 1, "completion_tokens": 0}}),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let client = client_for(&base_url, &dir.path().join("usage.json"));

        let err = client.generate("hello", 1024, 0.0).await.unwrap_err();
        assert!(matches!(err, NebiusError::BadResponse(_)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_request_shape_is_openai_compatible() {
        // The mock echoes the request body back inside the reply text so
        // the test can assert on the exact JSON the client sends.
        let hits = Arc::new(AtomicUsize::new(0));
        let seen: Arc<tokio::sync::Mutex<Option<serde_json::Value>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let seen_clone = seen.clone();
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |axum::Json(v): axum::Json<serde_json::Value>| {
                let hits = hits.clone();
                let seen_clone = seen_clone.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    *seen_clone.lock().await = Some(v.clone());
                    (axum::http::StatusCode::OK, axum::Json(canned_reply()))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let client = client_for(&format!("http://{addr}/v1"), &dir.path().join("usage.json"));
        client.generate("hello there", 512, 0.7).await.unwrap();

        let body = seen.lock().await.clone().unwrap();
        assert_eq!(body["model"], DEFAULT_MODEL);
        assert_eq!(body["max_tokens"], 512);
        // f32 0.7 serializes as 0.699999988..., so compare loosely.
        let temp = body["temperature"].as_f64().unwrap();
        assert!((temp - 0.7).abs() < 1e-6, "temperature: {temp}");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert!(messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("SIGIL-OS"));
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "hello there");
    }
}
