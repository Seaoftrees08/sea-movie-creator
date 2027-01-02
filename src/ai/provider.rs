//! AI チャットプロバイダの共通トレイト、設定種別、ストリーミングイベント、機密文字列型。

use std::fmt;
use std::sync::{Arc, atomic::AtomicBool};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// ログや `Debug` 出力で生文字列を漏洩させない API キー保持ラッパ。
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SecretString(String);

impl SecretString {
    /// 新しいシークレット値を生成する（前後空白を除去）。
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into().trim().to_owned())
    }

    /// 秘匿された生の値を参照する（HTTP ヘッダ送出等の送信境界専用）。
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// 空文字かどうかを返す。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            f.write_str("SecretString(<empty>)")
        } else {
            f.write_str("SecretString(***REDACTED***)")
        }
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***REDACTED***")
    }
}

/// AI プロバイダ通信・構成に関するエラー型。
#[derive(Debug, Error)]
pub enum AiError {
    /// API キーが環境変数にも OS 資格情報ストアにも見当たらない。
    #[error("API key missing for {provider}; set {env_hint} or store it in OS keyring")]
    MissingCredentials {
        /// 対象プロバイダ名。
        provider: String,
        /// 案内用環境変数名。
        env_hint: String,
    },
    /// HTTP ステータスエラー。
    #[error("AI HTTP request failed with status {status}: {body}")]
    HttpStatus {
        /// HTTP ステータスコード。
        status: u16,
        /// エラーレスポンス本文（要約）。
        body: String,
    },
    /// ネットワーク・TLS・タイムアウト等のトランスポートエラー。
    #[error("AI transport error: {0}")]
    Transport(String),
    /// レスポンス JSON / SSE の構造解析失敗。
    #[error("AI response parse failed: {0}")]
    ParseFailed(String),
    /// AI プラグイン／外部 CLI アダプタのエラー。
    #[error("AI plugin failed: {0}")]
    PluginError(String),
    /// ユーザー操作等により AI 要求がキャンセルされた。
    #[error("AI request cancelled")]
    Cancelled,
    /// 入出力エラー。
    #[error("AI I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// AI モデルの思考・推論強度レベル (`Reasoning Effort` / `Thinking Level`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiThinkingLevel {
    /// プロバイダ既定（明示的な思考パラメータを上書きしない）。
    #[default]
    Auto,
    /// 軽量・高速推論 (`low`)。
    Low,
    /// バランス重視 (`medium`)。
    Medium,
    /// 深い推論 (`high`)。
    High,
    /// 最大推論（Antigravity `xhigh` / `Extra` 等）。
    Extra,
}

impl AiThinkingLevel {
    /// 全レベル候補一覧を返す。
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[Self::Auto, Self::Low, Self::Medium, Self::High, Self::Extra]
    }

    /// UI 表示用ラベルを返す。
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Extra => "Extra",
        }
    }

    /// モデルバッジ横などに添える短縮表記（`Auto` のときは `None`）。
    #[must_use]
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("Low"),
            Self::Medium => Some("Medium"),
            Self::High => Some("High"),
            Self::Extra => Some("Extra"),
        }
    }

    /// `agy acp` の `thought_level` 設定値を返す（`Auto` 時は `None`）。
    #[must_use]
    pub const fn acp_thought_level(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Extra => Some("xhigh"),
        }
    }

    /// `OpenAI` / `OpenRouter` 系 `reasoning_effort` 文字列を返す。
    #[must_use]
    pub const fn reasoning_effort(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High | Self::Extra => Some("high"),
        }
    }

    /// Google Gemini 2.5 向け `thinkingBudget` トークン数を返す。
    #[must_use]
    pub const fn gemini_thinking_budget(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Low => Some(1024),
            Self::Medium => Some(8192),
            Self::High => Some(24576),
            Self::Extra => Some(32768),
        }
    }

    /// Google Gemini 3 / 4 系 REST API 向け `thinkingLevel` 文字列を返す。
    #[must_use]
    pub const fn gemini_thinking_level(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("LOW"),
            Self::Medium => Some("MEDIUM"),
            Self::High | Self::Extra => Some("HIGH"),
        }
    }

    /// Anthropic Messages API 向け `thinking.budget_tokens` を返す。
    #[must_use]
    pub const fn anthropic_budget_tokens(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Low => Some(1024),
            Self::Medium => Some(4096),
            Self::High => Some(10240),
            Self::Extra => Some(16384),
        }
    }
}

/// UI のモデル選択メニューに表示するモデル定義。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AiModelPreset {
    /// API / プラグインへ渡すモデル識別子（または ACP プロファイル名）。
    pub id: &'static str,
    /// 人間向けの短い表示名。
    pub display_name: &'static str,
    /// UI 補助タグ（`"New"` 等）。
    pub badge: Option<&'static str>,
    /// 切り替え可能な思考レベル一覧（空スライスの場合はモデル固定）。
    pub thinking_levels: &'static [AiThinkingLevel],
    /// このモデル選択時の既定思考レベル。
    pub default_thinking: AiThinkingLevel,
    /// コンテキストウィンドウ上限トークン数（不明時は `None`）。
    pub context_window_tokens: Option<u64>,
    /// 100 万入力トークンあたりの概算単価（USD、不明・無料時は `None`）。
    pub input_price_per_1m_usd: Option<f64>,
    /// 100 万出力トークンあたりの概算単価（USD、不明・無料時は `None`）。
    pub output_price_per_1m_usd: Option<f64>,
}

const THINKING_AUTO_TO_HIGH: &[AiThinkingLevel] = &[
    AiThinkingLevel::Auto,
    AiThinkingLevel::Low,
    AiThinkingLevel::Medium,
    AiThinkingLevel::High,
];

const THINKING_LOW_TO_HIGH: &[AiThinkingLevel] = &[
    AiThinkingLevel::Low,
    AiThinkingLevel::Medium,
    AiThinkingLevel::High,
];

const THINKING_LOW_TO_EXTRA: &[AiThinkingLevel] = &[
    AiThinkingLevel::Low,
    AiThinkingLevel::Medium,
    AiThinkingLevel::High,
    AiThinkingLevel::Extra,
];

const OPENAI_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "gpt-4.1-mini",
        display_name: "GPT-4.1 Mini",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_047_576),
        input_price_per_1m_usd: Some(0.40),
        output_price_per_1m_usd: Some(1.60),
    },
    AiModelPreset {
        id: "gpt-4.1",
        display_name: "GPT-4.1",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_047_576),
        input_price_per_1m_usd: Some(2.00),
        output_price_per_1m_usd: Some(8.00),
    },
    AiModelPreset {
        id: "gpt-5",
        display_name: "GPT-5",
        badge: Some("New"),
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(400_000),
        input_price_per_1m_usd: Some(1.25),
        output_price_per_1m_usd: Some(10.00),
    },
    AiModelPreset {
        id: "gpt-5-mini",
        display_name: "GPT-5 Mini",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(400_000),
        input_price_per_1m_usd: Some(0.25),
        output_price_per_1m_usd: Some(2.00),
    },
    AiModelPreset {
        id: "o4-mini",
        display_name: "o4-mini",
        badge: None,
        thinking_levels: THINKING_LOW_TO_HIGH,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: Some(1.10),
        output_price_per_1m_usd: Some(4.40),
    },
    AiModelPreset {
        id: "o3",
        display_name: "o3",
        badge: None,
        thinking_levels: THINKING_LOW_TO_HIGH,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: Some(2.00),
        output_price_per_1m_usd: Some(8.00),
    },
];

const OPENROUTER_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "openrouter/auto",
        display_name: "OpenRouter Auto",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "google/gemini-2.5-pro",
        display_name: "Gemini 2.5 Pro",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_048_576),
        input_price_per_1m_usd: Some(1.25),
        output_price_per_1m_usd: Some(10.00),
    },
    AiModelPreset {
        id: "anthropic/claude-sonnet-4",
        display_name: "Claude Sonnet 4",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: Some(3.00),
        output_price_per_1m_usd: Some(15.00),
    },
    AiModelPreset {
        id: "openai/gpt-5",
        display_name: "GPT-5",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(400_000),
        input_price_per_1m_usd: Some(1.25),
        output_price_per_1m_usd: Some(10.00),
    },
    AiModelPreset {
        id: "openai/gpt-4.1-mini",
        display_name: "GPT-4.1 Mini",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_047_576),
        input_price_per_1m_usd: Some(0.40),
        output_price_per_1m_usd: Some(1.60),
    },
];

const OLLAMA_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "llama3.2",
        display_name: "Llama 3.2",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(32_768),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "qwen3:8b",
        display_name: "Qwen 3 (8B)",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(32_768),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "deepseek-r1:8b",
        display_name: "DeepSeek-R1 (8B)",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(32_768),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "gemma3:12b",
        display_name: "Gemma 3 (12B)",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(32_768),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
];

const GEMINI_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "gemini-2.5-flash",
        display_name: "Gemini 2.5 Flash",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_048_576),
        input_price_per_1m_usd: Some(0.15),
        output_price_per_1m_usd: Some(0.60),
    },
    AiModelPreset {
        id: "gemini-2.5-pro",
        display_name: "Gemini 2.5 Pro",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_048_576),
        input_price_per_1m_usd: Some(1.25),
        output_price_per_1m_usd: Some(10.00),
    },
    AiModelPreset {
        id: "gemini-2.5-flash-lite",
        display_name: "Gemini 2.5 Flash-Lite",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_048_576),
        input_price_per_1m_usd: Some(0.10),
        output_price_per_1m_usd: Some(0.40),
    },
];

const ANTHROPIC_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "claude-sonnet-4-20250514",
        display_name: "Claude Sonnet 4",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: Some(3.00),
        output_price_per_1m_usd: Some(15.00),
    },
    AiModelPreset {
        id: "claude-opus-4-1-20250805",
        display_name: "Claude Opus 4.1",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: Some(15.00),
        output_price_per_1m_usd: Some(75.00),
    },
    AiModelPreset {
        id: "claude-3-7-sonnet-20250219",
        display_name: "Claude 3.7 Sonnet",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: Some(3.00),
        output_price_per_1m_usd: Some(15.00),
    },
];

const ANTIGRAVITY_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "gemini-4-argon",
        display_name: "Gemini 4 Argon",
        badge: Some("New"),
        thinking_levels: THINKING_LOW_TO_HIGH,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(1_000_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "gemini-4-hydrogen",
        display_name: "Gemini 4 Hydrogen",
        badge: Some("New"),
        thinking_levels: THINKING_LOW_TO_EXTRA,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(1_000_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "gemini-pro-orchestrator-g1-pro",
        display_name: "Orchestrator (Argon)",
        badge: Some("New"),
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(1_000_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "gemini-3.8-flash",
        display_name: "Gemini 3.8 Flash",
        badge: None,
        thinking_levels: THINKING_LOW_TO_HIGH,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(1_000_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "claude-opus-5-5",
        display_name: "Claude Opus 5.5",
        badge: Some("New"),
        thinking_levels: THINKING_LOW_TO_HIGH,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "claude-sonnet-5-5",
        display_name: "Claude Sonnet 5.5",
        badge: Some("New"),
        thinking_levels: THINKING_LOW_TO_HIGH,
        default_thinking: AiThinkingLevel::Medium,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "gpt-oss-120b-medium",
        display_name: "GPT-OSS 120B (Medium)",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(128_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "plugin-default",
        display_name: "Auto (agy Default)",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: None,
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
];

const ACP_CLI_MODELS: &[AiModelPreset] = &[
    AiModelPreset {
        id: "claude",
        display_name: "Claude Code (ACP)",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "codex",
        display_name: "OpenAI Codex CLI (ACP)",
        badge: None,
        thinking_levels: THINKING_AUTO_TO_HIGH,
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: Some(200_000),
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
    AiModelPreset {
        id: "copilot",
        display_name: "GitHub Copilot CLI (ACP)",
        badge: None,
        thinking_levels: &[],
        default_thinking: AiThinkingLevel::Auto,
        context_window_tokens: None,
        input_price_per_1m_usd: None,
        output_price_per_1m_usd: None,
    },
];

const MOCK_MODELS: &[AiModelPreset] = &[AiModelPreset {
    id: "mock-editor-v1",
    display_name: "Mock Editor v1",
    badge: None,
    thinking_levels: &[],
    default_thinking: AiThinkingLevel::Auto,
    context_window_tokens: Some(32_000),
    input_price_per_1m_usd: None,
    output_price_per_1m_usd: None,
}];

/// 利用可能な組み込み HTTP・プラグイン AI プロバイダ種別。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    /// ローカル決定論テスト・オフライン確認用モックプロバイダ。
    #[default]
    Mock,
    /// `OpenAI` API (`https://api.openai.com/v1`)。
    OpenAi,
    /// `OpenRouter` API (`https://openrouter.ai/api/v1`)。
    OpenRouter,
    /// Ollama / LM Studio / vLLM 等の `OpenAI` 互換ローカル・カスタムエンドポイント。
    OllamaCompat,
    /// Google Gemini REST API (`generativelanguage.googleapis.com`)。
    Gemini,
    /// Anthropic Messages API (`api.anthropic.com`)。
    Anthropic,
    /// Phase C-2: `plugins/ai/` 配下の外部プロセスプラグイン。
    Plugin {
        /// AI プラグイン ID（例: `"sea.ai.antigravity"`, `"sea.ai.acp.claude"`）。
        plugin_id: String,
    },
}

impl AiProviderKind {
    /// UI 表示用ラベル。
    #[must_use]
    pub fn display_label(&self) -> String {
        match self {
            Self::Mock => "Mock (Offline Test)".to_owned(),
            Self::OpenAi => "OpenAI".to_owned(),
            Self::OpenRouter => "OpenRouter".to_owned(),
            Self::OllamaCompat => "Ollama / LM Studio / vLLM".to_owned(),
            Self::Gemini => "Google Gemini".to_owned(),
            Self::Anthropic => "Anthropic Claude".to_owned(),
            Self::Plugin { plugin_id } => format!("Plugin: {plugin_id}"),
        }
    }

    /// 推奨環境変数名を返す（不要な場合は `None`）。
    #[must_use]
    pub fn default_env_var(&self) -> Option<&'static str> {
        match self {
            Self::OpenAi | Self::OllamaCompat => Some("OPENAI_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::Mock | Self::Plugin { .. } => None,
        }
    }

    /// API キーが必須のプロバイダかどうか。
    #[must_use]
    pub const fn requires_api_key(&self) -> bool {
        matches!(
            self,
            Self::OpenAi | Self::OpenRouter | Self::Gemini | Self::Anthropic
        )
    }

    /// 既定ベース URL を返す。
    #[must_use]
    pub const fn default_base_url(&self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::OllamaCompat => "http://127.0.0.1:11434/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::Anthropic => "https://api.anthropic.com/v1",
            Self::Mock | Self::Plugin { .. } => "",
        }
    }

    /// 既定モデル ID を返す。
    #[must_use]
    pub const fn default_model(&self) -> &'static str {
        match self {
            Self::Mock => "mock-editor-v1",
            Self::OpenAi => "gpt-4.1-mini",
            Self::OpenRouter => "openrouter/auto",
            Self::OllamaCompat => "llama3.2",
            Self::Gemini => "gemini-2.5-flash",
            Self::Anthropic => "claude-sonnet-4-20250514",
            Self::Plugin { .. } => "plugin-default",
        }
    }

    /// OS 資格情報ストア（keyring）で使用するアカウント識別子。
    #[must_use]
    pub fn keyring_account(&self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("openai_api_key"),
            Self::OpenRouter => Some("openrouter_api_key"),
            Self::OllamaCompat => Some("ollama_compat_api_key"),
            Self::Gemini => Some("gemini_api_key"),
            Self::Anthropic => Some("anthropic_api_key"),
            Self::Mock | Self::Plugin { .. } => None,
        }
    }

    /// AI プラグインの実行時はプラグイン ID に応じた既定プロファイルがあるかを考慮し、
    /// `ai_settings.json` 等で使用する統一識別キー (`settings_key`) を返す。
    #[must_use]
    pub fn settings_key(&self) -> String {
        match self {
            Self::OpenAi => "open_ai".to_owned(),
            Self::OpenRouter => "open_router".to_owned(),
            Self::OllamaCompat => "ollama_compat".to_owned(),
            Self::Gemini => "gemini".to_owned(),
            Self::Anthropic => "anthropic".to_owned(),
            Self::Plugin { plugin_id } => format!("plugin:{plugin_id}"),
            Self::Mock => "mock".to_owned(),
        }
    }

    /// 手書き JSON 等で指定されたプロバイダキー文字列（エイリアス含む）を正規 `settings_key` へ統一する。
    #[must_use]
    pub fn normalize_settings_key(raw: &str) -> String {
        let trimmed = raw.trim().to_ascii_lowercase();
        match trimmed.as_str() {
            "openai" | "open_ai" => "open_ai".to_owned(),
            "openrouter" | "open_router" => "open_router".to_owned(),
            "ollama" | "ollama_compat" | "local" => "ollama_compat".to_owned(),
            "google_gemini" | "gemini" => "gemini".to_owned(),
            "claude" | "anthropic" => "anthropic".to_owned(),
            _ => trimmed,
        }
    }

    /// ユーザーが設定画面や JSON から自由にモデルを追加・編集できるプロバイダかを返す。
    #[must_use]
    pub const fn supports_custom_models(&self) -> bool {
        matches!(
            self,
            Self::OpenAi | Self::OpenRouter | Self::OllamaCompat | Self::Gemini | Self::Anthropic
        )
    }

    /// UI の API 切り替えコンボボックスに表示するプロバイダ一覧を返す。
    #[must_use]
    pub fn ui_selectable_providers() -> Vec<Self> {
        vec![
            Self::OpenAi,
            Self::OpenRouter,
            Self::OllamaCompat,
            Self::Gemini,
            Self::Anthropic,
            Self::Plugin {
                plugin_id: "sea.ai.antigravity".to_owned(),
            },
            Self::Plugin {
                plugin_id: "sea.ai.acp".to_owned(),
            },
        ]
    }

    /// UI のコンボボックス表示向けラベルを返す。
    #[must_use]
    pub fn ui_combo_label(&self) -> String {
        match self {
            Self::OpenAi => "OpenAI API".to_owned(),
            Self::OpenRouter => "OpenRouter API".to_owned(),
            Self::OllamaCompat => "Local (Ollama / LM Studio)".to_owned(),
            Self::Gemini => "Google Gemini API".to_owned(),
            Self::Anthropic => "Anthropic Claude API".to_owned(),
            Self::Plugin { plugin_id } => match plugin_id.as_str() {
                "sea.ai.antigravity" => "Antigravity (agy CLI)".to_owned(),
                "sea.ai.acp" => "ACP CLI (Claude / Codex / Copilot)".to_owned(),
                _ => format!("Plugin: {plugin_id}"),
            },
            Self::Mock => "Mock (Offline Test)".to_owned(),
        }
    }

    /// このプロバイダで利用可能なモデル定義カタログを返す。
    #[must_use]
    pub fn model_catalog(&self) -> &'static [AiModelPreset] {
        match self {
            Self::Mock => MOCK_MODELS,
            Self::OpenAi => OPENAI_MODELS,
            Self::OpenRouter => OPENROUTER_MODELS,
            Self::OllamaCompat => OLLAMA_MODELS,
            Self::Gemini => GEMINI_MODELS,
            Self::Anthropic => ANTHROPIC_MODELS,
            Self::Plugin { plugin_id } => match plugin_id.as_str() {
                "sea.ai.antigravity" => ANTIGRAVITY_MODELS,
                "sea.ai.acp" => ACP_CLI_MODELS,
                _ => MOCK_MODELS,
            },
        }
    }

    /// モデル ID に一致するカタログ定義を検索する。
    #[must_use]
    pub fn model_preset(&self, model_id: &str) -> Option<&'static AiModelPreset> {
        self.model_catalog().iter().find(|m| m.id == model_id)
    }

    /// UI でこのプロバイダを選んだときの推奨初期モデル ID を返す。
    #[must_use]
    pub fn preferred_default_model(&self) -> &'static str {
        self.model_catalog()
            .first()
            .map_or_else(|| self.default_model(), |m| m.id)
    }

    /// UI でこのプロバイダを選んだときの推奨初期思考レベルを返す。
    #[must_use]
    pub fn default_thinking_level(&self) -> AiThinkingLevel {
        self.model_catalog()
            .first()
            .map_or(AiThinkingLevel::Auto, |m| m.default_thinking)
    }
}

/// 会話メッセージの発言者ロール。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRole {
    /// システム指示。
    System,
    /// ユーザー入力。
    User,
    /// AI アシスタント応答。
    Assistant,
}

/// チャットスレッド上の 1 ターン分のメッセージ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiChatMessage {
    /// 発言ロール。
    pub role: AiRole,
    /// 本文テキスト。
    pub content: String,
}

/// AI プロバイダへ渡す 1 回分の編集推論リクエスト。
#[derive(Debug, Clone)]
pub struct AiRequest {
    /// `EditCommand` ルール・座標系・出力形式を指定するシステムプロンプト。
    pub system_prompt: String,
    /// `schemars` 自動生成の `EditCommand` JSON Schema。
    pub command_schema_json: serde_json::Value,
    /// 現在タイムラインのコンパクト要約 JSON。
    pub context_summary: serde_json::Value,
    /// 直近の会話履歴。
    pub history: Vec<AiChatMessage>,
    /// 今回のユーザー指示文。
    pub user_prompt: String,
    /// 可能であればストリーミング受信を試みる。
    pub stream: bool,
}

impl AiRequest {
    /// システム指示・スキーマ・タイムライン要約・履歴・ユーザー指示を含む推定入力文字数を返す。
    #[must_use]
    pub fn estimated_input_chars(&self) -> usize {
        let history_chars: usize = self
            .history
            .iter()
            .map(|msg| msg.content.chars().count().saturating_add(16))
            .sum();
        let schema_chars = self.command_schema_json.to_string().chars().count();
        let summary_chars = self.context_summary.to_string().chars().count();
        self.system_prompt
            .chars()
            .count()
            .saturating_add(schema_chars)
            .saturating_add(summary_chars)
            .saturating_add(history_chars)
            .saturating_add(self.user_prompt.chars().count())
    }
}

/// AI 応答 1 ターン分のトークン使用量・概算コストメタデータ。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiTokenUsage {
    /// 入力（プロンプト／コンテキスト）トークン数。
    pub input_tokens: u64,
    /// 出力（生成・推論）トークン数。
    pub output_tokens: u64,
    /// 合計トークン数。
    pub total_tokens: u64,
    /// プロバイダから直接返された利用額（USD、例: `OpenRouter` の `usage.cost`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// プロバイダ非返却のため文字数等から推定した値なら `true`。
    pub is_estimated: bool,
}

impl AiTokenUsage {
    /// 文字数から概算トークン使用量を推定する（外部 CLI 等が usage を返さない場合用）。
    #[must_use]
    pub fn estimate_from_chars(input_chars: usize, output_chars: usize) -> Self {
        let input_tokens = estimate_tokens_for_char_count(input_chars);
        let output_tokens = estimate_tokens_for_char_count(output_chars);
        Self {
            input_tokens,
            output_tokens,
            total_tokens: input_tokens.saturating_add(output_tokens),
            cost_usd: None,
            is_estimated: true,
        }
    }

    /// モデル単価（100 万トークンあたり USD）を用いてこのターンの概算コスト（USD）を算出する。
    #[must_use]
    pub fn resolved_cost_usd(
        &self,
        input_price_per_1m_usd: Option<f64>,
        output_price_per_1m_usd: Option<f64>,
    ) -> Option<f64> {
        if let Some(exact) = self.cost_usd
            && exact.is_finite()
            && exact >= 0.0
        {
            return Some(exact);
        }
        let in_price = input_price_per_1m_usd?;
        let out_price = output_price_per_1m_usd?;
        let cost = (tokens_to_f64(self.input_tokens) * in_price
            + tokens_to_f64(self.output_tokens) * out_price)
            / 1_000_000.0;
        cost.is_finite().then_some(cost.max(0.0))
    }
}

fn estimate_tokens_for_char_count(char_count: usize) -> u64 {
    if char_count == 0 {
        0
    } else {
        u64::try_from(char_count.div_ceil(4)).unwrap_or(u64::MAX)
    }
}

fn tokens_to_f64(tokens: u64) -> f64 {
    f64::from(u32::try_from(tokens).unwrap_or(u32::MAX))
}

/// AI プロバイダからの完了応答。
#[derive(Debug, Clone, PartialEq)]
pub struct AiResponse {
    /// モデルが出力した生テキスト（通常は `EditCommand` JSON を含む）。
    pub raw_text: String,
    /// 実際に応答を返したモデル名／プロバイダ名。
    pub model: String,
    /// 抽出または推定されたトークン使用量メタデータ。
    pub usage: Option<AiTokenUsage>,
}

/// ストリーミング受信・非同期処理中に通知されるイベント。
#[derive(Debug, Clone, PartialEq)]
pub enum AiStreamEvent {
    /// 接続中・待機中などの状態変化通知。
    Status(String),
    /// 思考過程の逐次テキスト差分チャンク。
    ThoughtDelta(String),
    /// 外部ツール等の作業アクティビティヒント。
    ActivityHint(String),
    /// 逐次生成されたテキスト差分チャンク。
    DeltaText(String),
    /// 全文受信完了。
    Completed(AiResponse),
    /// 失敗通知。
    Failed(String),
}

/// AI 編集プランの承認・適用モード。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiApprovalMode {
    /// 適用前に差分カードを確認し、「承認して適用」押下で反映する（既定）。
    #[default]
    Manual,
    /// ドライラン検証を通過した編集プランを自動でタイムラインへ適用する（1 クリック Undo 可能）。
    Autopilot,
}

impl AiApprovalMode {
    /// UI セレクタに表示する短いモード名を返す。
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Autopilot => "Autopilot",
        }
    }

    /// ドロップダウンメニュー内で表示する説明付きラベルを返す。
    #[must_use]
    pub const fn menu_label(self) -> &'static str {
        match self {
            Self::Manual => "Manual（承認して適用）",
            Self::Autopilot => "Autopilot（検証後に自動適用）",
        }
    }
}

/// Vision バッチ解析時の画像パッキング方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionPackingMode {
    /// 複数画像を番号バッジ付きグリッド 1 枚（コンタクトシート）へ統合して送信（既定）。
    #[default]
    ContactSheet,
    /// 各画像を個別画像パートとして送信（従来方式）。
    Individual,
}

/// シェル実行ツール（`run_shell_command`）の 3 段階承認モード。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellExecutionApprovalMode {
    /// 危険操作以外は自動実行する（`HighRisk` のみユーザー承認、`Blocked` は常に拒否）。
    AutoSafe,
    /// 安全な読み取り専用操作のみ自動実行し、変更・ネットワーク・高リスク操作で確認する（既定）。
    #[default]
    AskOnRisky,
    /// すべてのコマンド実行前に毎回確認する（`Blocked` は常に拒否）。
    AlwaysAsk,
}

impl ShellExecutionApprovalMode {
    /// JSON / 監査ログ用の固定識別文字列を返す。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoSafe => "auto_safe",
            Self::AskOnRisky => "ask_on_risky",
            Self::AlwaysAsk => "always_ask",
        }
    }
}

/// エージェント実行時の安全制御・レート制限・Vision バッチ・シェル実行設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRuntimeSettings {
    /// 1 ターンあたりの自律ステップ（ツール／LLM 呼出）上限。`0` は無制限。
    #[serde(default)]
    pub max_steps_per_turn: u32,
    /// 外部 LLM 呼び出し間の最小待機時間（ミリ秒）。高頻度連続呼び出しによるアカウント制限対策用。
    #[serde(default)]
    pub min_llm_interval_ms: u64,
    /// Vision バッチ解析で 1 リクエストに含める画像枚数（`Individual` モード用）。
    #[serde(default = "default_vision_batch_size")]
    pub vision_batch_size: usize,
    /// Vision 送信用サムネイルの長辺上限ピクセル数（`Individual` モード用）。
    #[serde(default = "default_vision_max_edge_px")]
    pub vision_max_edge_px: u32,
    /// Vision バッチのパッキング方式（既定 `ContactSheet`）。
    #[serde(default)]
    pub vision_packing_mode: VisionPackingMode,
    /// Vision 送信用 JPEG 品質 (`40..=90`、既定 `68`)。
    #[serde(default = "default_vision_jpeg_quality")]
    pub vision_jpeg_quality: u8,
    /// コンタクトシートの横列数 (`1..=4`、既定 `3`)。
    #[serde(default = "default_vision_contact_sheet_cols")]
    pub vision_contact_sheet_cols: u8,
    /// コンタクトシートの縦行数 (`1..=4`、既定 `2`)。
    #[serde(default = "default_vision_contact_sheet_rows")]
    pub vision_contact_sheet_rows: u8,
    /// コンタクトシート各タイルの長辺上限ピクセル数 (`128..=1024`、既定 `320`)。
    #[serde(default = "default_vision_contact_sheet_tile_px")]
    pub vision_contact_sheet_tile_px: u32,
    /// シェル実行ツールの承認モード（既定 `AskOnRisky`）。
    #[serde(default)]
    pub shell_approval_mode: ShellExecutionApprovalMode,
    /// シェル実行ツールのタイムアウト秒数 (`5..=120`、既定 `30`)。
    #[serde(default = "default_shell_timeout_secs")]
    pub shell_timeout_secs: u64,
}

const fn default_shell_timeout_secs() -> u64 {
    30
}

const fn default_vision_batch_size() -> usize {
    6
}

const fn default_vision_max_edge_px() -> u32 {
    512
}

const fn default_vision_jpeg_quality() -> u8 {
    68
}

const fn default_vision_contact_sheet_cols() -> u8 {
    3
}

const fn default_vision_contact_sheet_rows() -> u8 {
    2
}

const fn default_vision_contact_sheet_tile_px() -> u32 {
    320
}

impl Default for AgentRuntimeSettings {
    fn default() -> Self {
        Self {
            max_steps_per_turn: 0,
            min_llm_interval_ms: 0,
            vision_batch_size: default_vision_batch_size(),
            vision_max_edge_px: default_vision_max_edge_px(),
            vision_packing_mode: VisionPackingMode::default(),
            vision_jpeg_quality: default_vision_jpeg_quality(),
            vision_contact_sheet_cols: default_vision_contact_sheet_cols(),
            vision_contact_sheet_rows: default_vision_contact_sheet_rows(),
            vision_contact_sheet_tile_px: default_vision_contact_sheet_tile_px(),
            shell_approval_mode: ShellExecutionApprovalMode::default(),
            shell_timeout_secs: default_shell_timeout_secs(),
        }
    }
}

/// シェル実行タイムアウトの最小秒数。
pub const MIN_SHELL_TIMEOUT_SECS: u64 = 5;
/// シェル実行タイムアウトの最大秒数。
pub const MAX_SHELL_TIMEOUT_SECS: u64 = 120;

/// Vision 1 バッチあたり最小画像枚数 (`Individual` モード用)。
pub const MIN_VISION_BATCH_SIZE: usize = 1;
/// Vision 1 バッチあたり最大画像枚数 (`Individual` モード用)。
pub const MAX_VISION_BATCH_SIZE: usize = 12;
/// Vision 個別サムネイル長辺の最小ピクセル数。
pub const MIN_VISION_MAX_EDGE_PX: u32 = 128;
/// Vision 個別サムネイル長辺の最大ピクセル数。
pub const MAX_VISION_MAX_EDGE_PX: u32 = 2048;
/// Vision JPEG エンコード品質の最小値。
pub const MIN_VISION_JPEG_QUALITY: u8 = 40;
/// Vision JPEG エンコード品質の最大値。
pub const MAX_VISION_JPEG_QUALITY: u8 = 90;
/// コンタクトシート列・行数の最小値。
pub const MIN_CONTACT_SHEET_DIM: u8 = 1;
/// コンタクトシート列・行数の最大値。
pub const MAX_CONTACT_SHEET_DIM: u8 = 4;
/// コンタクトシート 1 タイルの最小長辺ピクセル数。
pub const MIN_CONTACT_SHEET_TILE_PX: u32 = 128;
/// コンタクトシート 1 タイルの最大長辺ピクセル数。
pub const MAX_CONTACT_SHEET_TILE_PX: u32 = 1024;

impl AgentRuntimeSettings {
    /// すべての Vision / コンタクトシート設定を有効許容範囲へ丸めたコピーを返す。
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            max_steps_per_turn: self.max_steps_per_turn,
            min_llm_interval_ms: self.min_llm_interval_ms,
            vision_batch_size: self
                .vision_batch_size
                .clamp(MIN_VISION_BATCH_SIZE, MAX_VISION_BATCH_SIZE),
            vision_max_edge_px: self
                .vision_max_edge_px
                .clamp(MIN_VISION_MAX_EDGE_PX, MAX_VISION_MAX_EDGE_PX),
            vision_packing_mode: self.vision_packing_mode,
            vision_jpeg_quality: self
                .vision_jpeg_quality
                .clamp(MIN_VISION_JPEG_QUALITY, MAX_VISION_JPEG_QUALITY),
            vision_contact_sheet_cols: self
                .vision_contact_sheet_cols
                .clamp(MIN_CONTACT_SHEET_DIM, MAX_CONTACT_SHEET_DIM),
            vision_contact_sheet_rows: self
                .vision_contact_sheet_rows
                .clamp(MIN_CONTACT_SHEET_DIM, MAX_CONTACT_SHEET_DIM),
            vision_contact_sheet_tile_px: self
                .vision_contact_sheet_tile_px
                .clamp(MIN_CONTACT_SHEET_TILE_PX, MAX_CONTACT_SHEET_TILE_PX),
            shell_approval_mode: self.shell_approval_mode,
            shell_timeout_secs: self
                .shell_timeout_secs
                .clamp(MIN_SHELL_TIMEOUT_SECS, MAX_SHELL_TIMEOUT_SECS),
        }
    }

    /// 明示保存や JSON 直接編集時に各設定値が許容範囲内か検証する。
    ///
    /// # Errors
    ///
    /// いずれかのフィールドが許可範囲外の場合。
    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_SHELL_TIMEOUT_SECS..=MAX_SHELL_TIMEOUT_SECS).contains(&self.shell_timeout_secs) {
            return Err(format!(
                "runtime.shell_timeout_secs は {MIN_SHELL_TIMEOUT_SECS}..={MAX_SHELL_TIMEOUT_SECS} の範囲で指定してください"
            ));
        }
        if !(MIN_VISION_BATCH_SIZE..=MAX_VISION_BATCH_SIZE).contains(&self.vision_batch_size) {
            return Err(format!(
                "runtime.vision_batch_size は {MIN_VISION_BATCH_SIZE}..={MAX_VISION_BATCH_SIZE} の範囲で指定してください"
            ));
        }
        if !(MIN_VISION_MAX_EDGE_PX..=MAX_VISION_MAX_EDGE_PX).contains(&self.vision_max_edge_px) {
            return Err(format!(
                "runtime.vision_max_edge_px は {MIN_VISION_MAX_EDGE_PX}..={MAX_VISION_MAX_EDGE_PX} の範囲で指定してください"
            ));
        }
        if !(MIN_VISION_JPEG_QUALITY..=MAX_VISION_JPEG_QUALITY).contains(&self.vision_jpeg_quality)
        {
            return Err(format!(
                "runtime.vision_jpeg_quality は {MIN_VISION_JPEG_QUALITY}..={MAX_VISION_JPEG_QUALITY} の範囲で指定してください"
            ));
        }
        if !(MIN_CONTACT_SHEET_DIM..=MAX_CONTACT_SHEET_DIM)
            .contains(&self.vision_contact_sheet_cols)
        {
            return Err(format!(
                "runtime.vision_contact_sheet_cols は {MIN_CONTACT_SHEET_DIM}..={MAX_CONTACT_SHEET_DIM} の範囲で指定してください"
            ));
        }
        if !(MIN_CONTACT_SHEET_DIM..=MAX_CONTACT_SHEET_DIM)
            .contains(&self.vision_contact_sheet_rows)
        {
            return Err(format!(
                "runtime.vision_contact_sheet_rows は {MIN_CONTACT_SHEET_DIM}..={MAX_CONTACT_SHEET_DIM} の範囲で指定してください"
            ));
        }
        if !(MIN_CONTACT_SHEET_TILE_PX..=MAX_CONTACT_SHEET_TILE_PX)
            .contains(&self.vision_contact_sheet_tile_px)
        {
            return Err(format!(
                "runtime.vision_contact_sheet_tile_px は {MIN_CONTACT_SHEET_TILE_PX}..={MAX_CONTACT_SHEET_TILE_PX} の範囲で指定してください"
            ));
        }
        Ok(())
    }
}

/// マルチモーダル会話メッセージ内の 1 コンテンツパート。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AiContentPart {
    /// テキストパート。
    Text {
        /// 本文テキスト。
        text: String,
    },
    /// Base64 エンコードされた画像データ（長辺縮小済みサムネイル等）。
    ImageData {
        /// MIME 種別（例: `"image/jpeg"`, `"image/png"`）。
        mime_type: String,
        /// Base64 文字列。
        base64_data: String,
    },
}

impl AiContentPart {
    /// テキストパートを構築する。
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// バイト列を Base64 化して画像パートを構築する。
    #[must_use]
    pub fn image_bytes(mime_type: impl Into<String>, bytes: &[u8]) -> Self {
        Self::ImageData {
            mime_type: mime_type.into(),
            base64_data: encode_base64(bytes),
        }
    }
}

/// LLM へ通知するツール定義（Function Calling / JSON フォールバック共通）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolDefinition {
    /// 一意なツール識別名。
    pub name: String,
    /// ツール機能・使い方の説明文。
    pub description: String,
    /// 引数の JSON Schema オブジェクト。
    pub parameters_schema: serde_json::Value,
}

/// Anthropic 等がマルチターン Tool Use 時に再送を要求する署名付き思考ブロック。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiThinkingBlock {
    /// 思考テキスト本体。
    #[serde(default)]
    pub thinking: String,
    /// プロバイダ発行の署名文字列。
    #[serde(default)]
    pub signature: String,
    /// Anthropic `redacted_thinking` ブロックの生データ（任意・後方互換）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_data: Option<String>,
}

impl AiThinkingBlock {
    /// Anthropic API へ再送可能な有効 `thinking` / `redacted_thinking` ブロックかを返す。
    #[must_use]
    pub fn is_valid_anthropic(&self) -> bool {
        !self.signature.is_empty() || self.redacted_data.as_deref().is_some_and(|d| !d.is_empty())
    }
}

/// LLM 応答から抽出された 1 件のツール呼び出し要求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolCall {
    /// プロバイダまたはホストが割り当てる呼び出し ID。
    pub id: String,
    /// 呼び出すツール名。
    pub name: String,
    /// ツール引数 JSON。
    #[serde(default)]
    pub arguments: serde_json::Value,
    /// Gemini 3/4 等が返すツール呼び出し思考署名（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
}

/// マルチターン・ツール実行を含むエージェント推論用メッセージ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum AiTurnMessage {
    /// システム追記事項。
    System {
        /// 本文。
        text: String,
    },
    /// ユーザー入力（テキストおよび任意画像）。
    User {
        /// コンテンツパート列。
        parts: Vec<AiContentPart>,
    },
    /// アシスタントのテキスト応答・ツール呼び出し宣言。
    Assistant {
        /// 応答テキスト（ツール呼び出しのみ時は `None`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// モデルが返した署名付き思考ブロック群（任意）。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        thinking_blocks: Vec<AiThinkingBlock>,
        /// 要求されたツール呼び出し一覧。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<AiToolCall>,
    },
    /// ツール実行結果のフィードバック。
    ToolResult {
        /// 対応する [`AiToolCall::id`]。
        tool_call_id: String,
        /// 実行したツール名。
        name: String,
        /// JSON 文字列化された実行結果。
        content_json: String,
        /// 実行エラーだった場合 `true`。
        #[serde(default)]
        is_error: bool,
    },
}

impl AiTurnMessage {
    /// テキストのみのユーザーメッセージを生成する。
    #[must_use]
    pub fn user_text(text: impl Into<String>) -> Self {
        Self::User {
            parts: vec![AiContentPart::text(text)],
        }
    }
}

/// マルチモーダル・ツール呼び出し対応の AI エージェントターンリクエスト。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiAgentTurnRequest {
    /// システム指示文。
    pub system_prompt: String,
    /// これまでの会話・ツール実行履歴。
    pub messages: Vec<AiTurnMessage>,
    /// 今回のターンで利用可能なツール一覧。
    #[serde(default)]
    pub tools: Vec<AiToolDefinition>,
    /// `tools` 未使用時に期待する構造化 JSON Schema（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_json_schema: Option<serde_json::Value>,
    /// 温度パラメータ（省略時は既定値 `0.2` 相当）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

impl AiAgentTurnRequest {
    /// システム指示および会話・ツール結果列から推定入力文字数（Unicode スカラー値数）を返す。
    #[must_use]
    pub fn estimated_input_chars(&self) -> usize {
        let messages_chars: usize = self
            .messages
            .iter()
            .map(|m| match m {
                AiTurnMessage::System { text } => text.chars().count(),
                AiTurnMessage::User { parts } => parts
                    .iter()
                    .map(|p| match p {
                        AiContentPart::Text { text } => text.chars().count(),
                        AiContentPart::ImageData { base64_data, .. } => base64_data.len() / 16,
                    })
                    .sum(),
                AiTurnMessage::Assistant { text, .. } => {
                    text.as_ref().map_or(0, |s| s.chars().count()) + 64
                }
                AiTurnMessage::ToolResult { content_json, .. } => content_json.chars().count(),
            })
            .sum();
        self.system_prompt
            .chars()
            .count()
            .saturating_add(messages_chars)
    }
}

/// マルチモーダル・ツール呼び出し対応の AI エージェントターン応答。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiAgentTurnResponse {
    /// テキスト応答（存在する場合）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// モデルが返した署名付き思考ブロック群（任意）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_blocks: Vec<AiThinkingBlock>,
    /// モデルが要求したツール呼び出し一覧。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<AiToolCall>,
    /// 実際に応答したモデル名。
    pub model: String,
    /// プロバイダが返した終了理由（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// トークン使用量・コストメタデータ（任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AiTokenUsage>,
}

impl AiAgentTurnResponse {
    /// 応答テキスト・ツール呼び出し数から推定出力文字数を返す。
    #[must_use]
    pub fn estimated_output_chars(&self) -> usize {
        self.text
            .as_ref()
            .map_or(0, |s| s.chars().count())
            .saturating_add(self.tool_calls.len().saturating_mul(120))
    }
}

/// 組み込み HTTP・Mock・外部プラグインを統一的に扱う AI プロバイダトレイト。
pub trait AiProvider: Send + Sync {
    /// 識別子文字列。
    fn id(&self) -> &str;

    /// UI 表示名称。
    fn display_name(&self) -> &str;

    /// 画像（マルチモーダル）入力に対応しているか。
    fn supports_vision(&self) -> bool {
        false
    }

    /// Native Tool Calling / Function Calling に対応しているか。
    fn supports_native_tools(&self) -> bool {
        false
    }

    /// プロンプトを送信し、逐次イベントをコールバックへ流しながら完了応答を返す。
    ///
    /// # Errors
    ///
    /// 認証情報欠如・通信失敗・レスポンス解析不正時に [`AiError`] を返す。
    fn send_streaming(
        &self,
        request: &AiRequest,
        on_event: &mut dyn FnMut(AiStreamEvent),
    ) -> Result<AiResponse, AiError>;

    /// マルチモーダル・ツール呼び出し対応のエージェントターンを実行する。
    ///
    /// 既定実装は Native Tool Calling 非対応プロバイダ向けに `tools` 定義をテキストプロンプトへ
    /// 埋め込み、[`Self::send_streaming`] 経由で構造化 JSON 応答を解析するフォールバックを提供します。
    ///
    /// # Errors
    ///
    /// 認証情報欠如・通信失敗・応答解析エラー時に [`AiError`] を返す。
    fn send_agent_turn(
        &self,
        request: &AiAgentTurnRequest,
        on_event: &mut dyn FnMut(AiStreamEvent),
    ) -> Result<AiAgentTurnResponse, AiError> {
        fallback_agent_turn_via_streaming(self, request, on_event)
    }

    /// キャンセルフラグ付きでマルチモーダル・ツール呼び出し対応のエージェントターンを実行する。
    ///
    /// # Errors
    ///
    /// 認証情報欠如・キャンセル・通信失敗・応答解析エラー時に [`AiError`] を返す。
    fn send_agent_turn_cancellable(
        &self,
        request: &AiAgentTurnRequest,
        cancel_flag: Option<&Arc<AtomicBool>>,
        on_event: &mut dyn FnMut(AiStreamEvent),
    ) -> Result<AiAgentTurnResponse, AiError> {
        if cancel_flag.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(AiError::Cancelled);
        }
        self.send_agent_turn(request, on_event)
    }
}

/// バイト列を標準 Base64（RFC 4648 パディング付き）文字列へエンコードする。
#[must_use]
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((triple >> 18) & 0x3F) as usize]));
        out.push(char::from(TABLE[((triple >> 12) & 0x3F) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(TABLE[((triple >> 6) & 0x3F) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(TABLE[(triple & 0x3F) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

/// テキストベースの統一 JSON アクションモード向けツール指示文を生成する。
#[must_use]
pub(crate) fn format_tools_fallback_instructions(tools: &[AiToolDefinition]) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let tools_json = serde_json::to_string_pretty(tools).unwrap_or_else(|_| "[]".to_owned());
    format!(
        "\n\n# Available Tools (JSON Action Mode)\n\
         If you need to invoke tools before answering, reply ONLY with a JSON object:\n\
         {{\"tool_calls\":[{{\"name\":\"<tool_name>\",\"arguments\":{{...}}}}],\"message\":\"optional status\"}}\n\
         If no tool calls are needed, reply with your final text or JSON directly.\n\n{tools_json}"
    )
}

/// マルチモーダルエージェント要求からレガシーテキスト形式の [`AiRequest`] と添付画像一覧を抽出する。
#[must_use]
pub(crate) fn build_fallback_legacy_request(
    request: &AiAgentTurnRequest,
    extract_images: bool,
) -> (AiRequest, Vec<(String, String)>) {
    let mut sys = request.system_prompt.clone();
    sys.push_str(&format_tools_fallback_instructions(&request.tools));

    let (history, last_user_prompt, images) =
        split_fallback_messages_and_prompt(&request.messages, extract_images);

    let legacy_req = AiRequest {
        system_prompt: sys,
        command_schema_json: request
            .response_json_schema
            .clone()
            .unwrap_or_else(|| serde_json::json!({})),
        context_summary: serde_json::json!({}),
        history,
        user_prompt: last_user_prompt,
        stream: true,
    };
    (legacy_req, images)
}

fn fallback_agent_turn_via_streaming<P: AiProvider + ?Sized>(
    provider: &P,
    request: &AiAgentTurnRequest,
    on_event: &mut dyn FnMut(AiStreamEvent),
) -> Result<AiAgentTurnResponse, AiError> {
    let (legacy_req, _) = build_fallback_legacy_request(request, false);
    let resp = provider.send_streaming(&legacy_req, on_event)?;
    let mut parsed = parse_fallback_agent_response(&resp.raw_text, &resp.model);
    parsed.usage = resp.usage;
    Ok(parsed)
}

fn split_fallback_messages_and_prompt(
    messages: &[AiTurnMessage],
    extract_images: bool,
) -> (Vec<AiChatMessage>, String, Vec<(String, String)>) {
    let mut extracted_images = Vec::new();
    // 末尾に ToolResult が複数連続する場合は全件を user_prompt 側へ集約し、history と分断されないようにする。
    let trailing_tool_start = messages
        .iter()
        .rposition(|m| !matches!(m, AiTurnMessage::ToolResult { .. }))
        .map_or(0, |idx| idx + 1);

    if trailing_tool_start < messages.len() {
        let history = messages[..trailing_tool_start]
            .iter()
            .map(|msg| {
                // 履歴側メッセージからは画像を回収しないため、フォールバック注記を必ず残す
                let (role, content, _) = render_turn_message_as_text(msg, false);
                AiChatMessage { role, content }
            })
            .collect();
        let tool_results = messages[trailing_tool_start..]
            .iter()
            .map(|msg| render_turn_message_as_text(msg, false).1)
            .collect::<Vec<_>>()
            .join("\n\n");
        let prompt = format!(
            "Based on the original user instruction in history and the latest tool execution results below, continue fulfilling the request.\n\
             If timeline edits are still required, invoke the appropriate editing tool via JSON Action Mode (`{{\"tool_calls\":[...]}}`).\n\
             Only provide a final Japanese summary after all required edits are applied.\n\n\
             {tool_results}"
        );
        return (history, prompt, extracted_images);
    }

    let mut history = Vec::new();
    let mut last_user_prompt = String::new();
    for (idx, msg) in messages.iter().enumerate() {
        let is_last = idx + 1 == messages.len();
        let should_extract = extract_images && is_last && matches!(msg, AiTurnMessage::User { .. });
        let (role, content, imgs) = render_turn_message_as_text(msg, should_extract);
        if is_last && role == AiRole::User {
            last_user_prompt = content;
            if should_extract {
                extracted_images.extend(imgs);
            }
        } else {
            history.push(AiChatMessage { role, content });
        }
    }
    if last_user_prompt.is_empty() {
        "Continue based on the conversation history above.".clone_into(&mut last_user_prompt);
    }
    (history, last_user_prompt, extracted_images)
}

fn render_turn_message_as_text(
    msg: &AiTurnMessage,
    omit_fallback_note_when_extracted: bool,
) -> (AiRole, String, Vec<(String, String)>) {
    match msg {
        AiTurnMessage::System { text } => (AiRole::System, text.clone(), Vec::new()),
        AiTurnMessage::User { parts } => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            let mut img_count = 0_usize;
            for part in parts {
                match part {
                    AiContentPart::Text { text } => texts.push(text.clone()),
                    AiContentPart::ImageData {
                        mime_type,
                        base64_data,
                    } => {
                        img_count += 1;
                        if omit_fallback_note_when_extracted {
                            images.push((mime_type.clone(), base64_data.clone()));
                        }
                    }
                }
            }
            if img_count > 0 && !omit_fallback_note_when_extracted {
                texts.push(format!(
                    "[{img_count} image(s) attached; provider text-fallback]"
                ));
            }
            (AiRole::User, texts.join("\n"), images)
        }
        AiTurnMessage::Assistant {
            text, tool_calls, ..
        } => {
            if tool_calls.is_empty() {
                (
                    AiRole::Assistant,
                    text.clone().unwrap_or_default(),
                    Vec::new(),
                )
            } else {
                let payload = serde_json::json!({
                    "message": text,
                    "tool_calls": tool_calls,
                });
                (AiRole::Assistant, payload.to_string(), Vec::new())
            }
        }
        AiTurnMessage::ToolResult {
            tool_call_id,
            name,
            content_json,
            is_error,
        } => {
            let status = if *is_error { "ERROR" } else { "OK" };
            (
                AiRole::User,
                format!("[ToolResult {name} id={tool_call_id} status={status}]\n{content_json}"),
                Vec::new(),
            )
        }
    }
}

pub(crate) fn parse_fallback_agent_response(raw_text: &str, model: &str) -> AiAgentTurnResponse {
    if let Some(val) = crate::ai::planner::extract_json_object_from_text(raw_text)
        && let Some(calls_arr) = val.get("tool_calls").and_then(serde_json::Value::as_array)
    {
        let mut parsed_calls = Vec::new();
        for (idx, item) in calls_arr.iter().enumerate() {
            if let Some(name) = item.get("name").and_then(serde_json::Value::as_str)
                && !name.trim().is_empty()
            {
                let id = item
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| format!("fallback_call_{idx}"), ToOwned::to_owned);
                let arguments = item
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                parsed_calls.push(AiToolCall {
                    id,
                    name: name.to_owned(),
                    arguments,
                    thought_signature: None,
                });
            }
        }
        if !parsed_calls.is_empty() {
            let note = val
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
            return AiAgentTurnResponse {
                text: note,
                thinking_blocks: Vec::new(),
                tool_calls: parsed_calls,
                model: model.to_owned(),
                finish_reason: Some("tool_calls".to_owned()),
                usage: None,
            };
        }
    }

    AiAgentTurnResponse {
        text: (!raw_text.trim().is_empty()).then(|| raw_text.to_owned()),
        thinking_blocks: Vec::new(),
        tool_calls: Vec::new(),
        model: model.to_owned(),
        finish_reason: Some("stop".to_owned()),
        usage: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_masks_debug_and_display() {
        let secret = SecretString::new("sk-live-very-secret-12345");
        let dbg = format!("{secret:?}");
        let disp = format!("{secret}");
        assert!(!dbg.contains("sk-live"));
        assert!(!dbg.contains("12345"));
        assert!(dbg.contains("REDACTED"));
        assert!(!disp.contains("12345"));
        assert_eq!(secret.expose(), "sk-live-very-secret-12345");
    }

    #[test]
    fn provider_catalog_and_thinking_level_mappings_are_consistent()
    -> Result<(), Box<dyn std::error::Error>> {
        let agy = AiProviderKind::Plugin {
            plugin_id: "sea.ai.antigravity".to_owned(),
        };
        assert_eq!(agy.preferred_default_model(), "gemini-4-argon");
        assert_eq!(agy.default_thinking_level(), AiThinkingLevel::Medium);
        let hydrogen = agy
            .model_preset("gemini-4-hydrogen")
            .ok_or("hydrogen preset missing")?;
        assert!(hydrogen.thinking_levels.contains(&AiThinkingLevel::Extra));
        assert_eq!(AiThinkingLevel::Extra.acp_thought_level(), Some("xhigh"));
        assert_eq!(AiThinkingLevel::Auto.acp_thought_level(), None);
        assert_eq!(AiProviderKind::ui_selectable_providers().len(), 7);
        Ok(())
    }

    #[test]
    fn base64_encoding_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn fallback_agent_parser_extracts_tool_calls_from_fenced_json() {
        let raw = "調べてみます。\n```json\n{\"tool_calls\":[{\"name\":\"inspect_media_folder\",\"arguments\":{\"path\":\"C:/photos\"}}],\"message\":\"スキャン開始\"}\n```";
        let parsed = parse_fallback_agent_response(raw, "ollama:qwen3");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "inspect_media_folder");
        assert_eq!(parsed.tool_calls[0].arguments["path"], "C:/photos");
        assert_eq!(parsed.text.as_deref(), Some("スキャン開始"));

        // 前後の説明文に波括弧 {foo} が含まれていても最初の有効なツール JSON を抽出できること
        let prose = "前提 {foo} を確認し、次の JSON を実行します: {\"tool_calls\":[{\"name\":\"validate_draft_plan\",\"arguments\":{}}]} 補足 {bar}";
        let parsed_prose = parse_fallback_agent_response(prose, "ollama:qwen3");
        assert_eq!(parsed_prose.tool_calls.len(), 1);
        assert_eq!(parsed_prose.tool_calls[0].name, "validate_draft_plan");
    }

    #[test]
    fn parse_fallback_agent_response_preserves_raw_text_when_no_tool_calls() {
        let raw = "確認しました。\n```json\n{\"type\":\"batch\",\"commands\":[]}\n```";
        let parsed = parse_fallback_agent_response(raw, "antigravity:gemini-4-argon");
        assert_eq!(parsed.tool_calls.len(), 0);
        assert_eq!(parsed.text.as_deref(), Some(raw));
    }

    struct RecordingFallbackProvider {
        captured: std::sync::Arc<std::sync::Mutex<Option<AiRequest>>>,
    }

    impl AiProvider for RecordingFallbackProvider {
        fn id(&self) -> &'static str {
            "recording"
        }

        fn display_name(&self) -> &'static str {
            "Recording"
        }

        fn send_streaming(
            &self,
            request: &AiRequest,
            on_event: &mut dyn FnMut(AiStreamEvent),
        ) -> Result<AiResponse, AiError> {
            *self
                .captured
                .lock()
                .map_err(|_| AiError::PluginError("lock poisoned".to_owned()))? =
                Some(request.clone());
            on_event(AiStreamEvent::DeltaText("完了しました。".to_owned()));
            Ok(AiResponse {
                raw_text: "完了しました。".to_owned(),
                model: "recording:m1".to_owned(),
                usage: None,
            })
        }
    }

    #[test]
    fn fallback_agent_turn_aggregates_all_trailing_tool_results_and_enables_streaming()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::{Arc, Mutex};

        let captured = Arc::new(Mutex::new(None));
        let provider = RecordingFallbackProvider {
            captured: Arc::clone(&captured),
        };
        let req = AiAgentTurnRequest {
            system_prompt: "SYS".to_owned(),
            messages: vec![
                AiTurnMessage::User {
                    parts: vec![AiContentPart::Text {
                        text: "# Original User Instruction\n字幕と画像を修正して".to_owned(),
                    }],
                },
                AiTurnMessage::Assistant {
                    text: Some("確認します".to_owned()),
                    thinking_blocks: Vec::new(),
                    tool_calls: vec![
                        AiToolCall {
                            id: "c1".to_owned(),
                            name: "get_timeline_summary".to_owned(),
                            arguments: serde_json::json!({}),
                            thought_signature: None,
                        },
                        AiToolCall {
                            id: "c2".to_owned(),
                            name: "get_capabilities".to_owned(),
                            arguments: serde_json::json!({ "include_schemas": true }),
                            thought_signature: None,
                        },
                    ],
                },
                AiTurnMessage::ToolResult {
                    tool_call_id: "c1".to_owned(),
                    name: "get_timeline_summary".to_owned(),
                    content_json: "{\"frames\":10800}".to_owned(),
                    is_error: false,
                },
                AiTurnMessage::ToolResult {
                    tool_call_id: "c2".to_owned(),
                    name: "get_capabilities".to_owned(),
                    content_json: "{\"schema\":\"ok\"}".to_owned(),
                    is_error: false,
                },
            ],
            tools: Vec::new(),
            response_json_schema: None,
            temperature: None,
        };

        let mut events = Vec::new();
        let resp = fallback_agent_turn_via_streaming(&provider, &req, &mut |ev| {
            events.push(ev);
        })?;
        assert_eq!(resp.text.as_deref(), Some("完了しました。"));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AiStreamEvent::DeltaText(t) if t == "完了しました。"))
        );

        let recorded = captured
            .lock()
            .map_err(|_| "lock poisoned")?
            .clone()
            .ok_or("request not captured")?;
        assert!(recorded.stream);
        assert_eq!(recorded.history.len(), 2);
        assert!(
            recorded.history[0]
                .content
                .contains("# Original User Instruction")
        );
        assert!(
            !recorded
                .history
                .iter()
                .any(|h| h.content.contains("[ToolResult"))
        );
        assert!(
            recorded
                .user_prompt
                .contains("[ToolResult get_timeline_summary id=c1 status=OK]")
        );
        assert!(
            recorded
                .user_prompt
                .contains("[ToolResult get_capabilities id=c2 status=OK]")
        );
        Ok(())
    }

    #[test]
    fn runtime_settings_deserialize_with_backward_compatible_vision_defaults()
    -> Result<(), Box<dyn std::error::Error>> {
        let legacy_json = r#"{"max_steps_per_turn":15,"min_llm_interval_ms":250,"vision_batch_size":4,"vision_max_edge_px":512}"#;
        let parsed: AgentRuntimeSettings = serde_json::from_str(legacy_json)?;
        assert_eq!(parsed.vision_packing_mode, VisionPackingMode::ContactSheet);
        assert_eq!(parsed.vision_jpeg_quality, 68);
        assert_eq!(parsed.vision_contact_sheet_cols, 3);
        assert_eq!(parsed.vision_contact_sheet_rows, 2);
        assert_eq!(parsed.vision_contact_sheet_tile_px, 320);
        Ok(())
    }

    #[test]
    fn split_fallback_preserves_image_note_on_history_user_turns() {
        let msgs_with_tool_tail = vec![
            AiTurnMessage::User {
                parts: vec![
                    AiContentPart::text("最初の画像を見て"),
                    AiContentPart::image_bytes("image/jpeg", b"img1"),
                ],
            },
            AiTurnMessage::ToolResult {
                tool_call_id: "c1".to_owned(),
                name: "noop".to_owned(),
                content_json: "{}".to_owned(),
                is_error: false,
            },
        ];
        let (hist1, _prompt1, imgs1) =
            split_fallback_messages_and_prompt(&msgs_with_tool_tail, true);
        assert_eq!(imgs1.len(), 0);
        assert_eq!(hist1.len(), 1);
        assert!(hist1[0].content.contains("provider text-fallback"));

        let msgs_with_new_user = vec![
            AiTurnMessage::User {
                parts: vec![
                    AiContentPart::text("1枚目"),
                    AiContentPart::image_bytes("image/jpeg", b"img1"),
                ],
            },
            AiTurnMessage::Assistant {
                text: Some("確認しました".to_owned()),
                thinking_blocks: Vec::new(),
                tool_calls: Vec::new(),
            },
            AiTurnMessage::User {
                parts: vec![
                    AiContentPart::text("2枚目"),
                    AiContentPart::image_bytes("image/jpeg", b"img2"),
                ],
            },
        ];
        let (hist2, prompt2, imgs2) = split_fallback_messages_and_prompt(&msgs_with_new_user, true);
        assert_eq!(imgs2.len(), 1);
        assert!(hist2[0].content.contains("provider text-fallback"));
        assert!(!prompt2.contains("provider text-fallback"));
    }
}
