//! 診断ログ出力・機密マスキング・ローテーション・グローバル panic フックを提供する本体機能モジュール。
//!
//! Windows の GUI 起動時は標準エラー出力が見えないため、`settings/` とは分離した
//! `logs/sea-movie-creator.log` とメモリ内リングバッファの両方へ記録する。

use std::backtrace::Backtrace;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, Once, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// ログ保存ディレクトリを上書きする環境変数名。
pub const ENV_LOG_DIR: &str = "SEA_LOG_DIR";
/// ログ出力レベルを指定する環境変数名（`error` / `warn` / `info` / `debug` / `trace`）。
pub const ENV_LOG_LEVEL: &str = "SEA_LOG";
/// 現行ログファイル名。
pub const LOG_FILE_NAME: &str = "sea-movie-creator.log";

const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_LOG_GENERATIONS: usize = 4;
const RECENT_RING_CAPACITY: usize = 200;
const MAX_LOG_LINE_BYTES: usize = 8192;
const REDACTED: &str = "***REDACTED***";

const SECRET_ENV_VARS: &[&str] = &[
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "ANTHROPIC_API_KEY",
    "HF_TOKEN",
];

static LOGGER: OnceLock<Mutex<DiagnosticLogger>> = OnceLock::new();
static PANIC_HOOK_INSTALLED: Once = Once::new();

/// ログの重要度レベル。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// 致命的エラー・異常終了・失敗。
    Error = 1,
    /// 警告・フォールバック・外部プラグイン `stderr`。
    Warn = 2,
    /// 主要ライフサイクル情報（既定）。
    Info = 3,
    /// 詳細デバッグ情報。
    Debug = 4,
    /// 高頻度トレース情報。
    Trace = 5,
}

impl LogLevel {
    /// ログ行出力用の大文字レベル名を返す。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }

    /// 文字列からログレベルを解析する（前後空白・大小文字無視）。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }
}

/// 優先順位（環境変数 `SEA_LOG_DIR` -> `<exe_dir>/logs` -> `<cwd>/logs`）でログディレクトリを解決する純粋関数。
#[must_use]
pub fn resolve_log_dir_from(
    env_override: Option<&str>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = env_override
        && !raw.trim().is_empty()
    {
        return Some(PathBuf::from(raw.trim()));
    }
    if let Some(dir) = exe_dir {
        return Some(dir.join("logs"));
    }
    cwd.map(|dir| dir.join("logs"))
}

/// 既定のポータブルログ保存ディレクトリを返す。
#[must_use]
pub fn default_log_dir() -> Option<PathBuf> {
    let env_override = std::env::var(ENV_LOG_DIR).ok();
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(Path::parent);
    let cwd = std::env::current_dir().ok();
    resolve_log_dir_from(env_override.as_deref(), exe_dir, cwd.as_deref())
}

thread_local! {
    static IN_LOGGER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct ReentrancyGuard;

impl ReentrancyGuard {
    fn try_enter() -> Option<Self> {
        IN_LOGGER.with(|flag| {
            if flag.get() {
                None
            } else {
                flag.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        IN_LOGGER.with(|flag| flag.set(false));
    }
}

fn with_global_logger<R>(f: impl FnOnce(&mut DiagnosticLogger) -> R) -> Option<R> {
    let _reentry = ReentrancyGuard::try_enter()?;
    let mutex = LOGGER.get()?;
    // DiagnosticLogger は単純なリングとフラグのみのため、毒化後も安全に回復してログ継続する
    let mut guard = mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(f(&mut guard))
}

/// 現在有効なログ保存ディレクトリを返す。
#[must_use]
pub fn active_log_dir() -> Option<PathBuf> {
    if let Some(dir) = with_global_logger(|guard| guard.log_dir.clone()).flatten() {
        return Some(dir);
    }
    default_log_dir()
}

/// 現在有効な現行ログファイルのパスを返す。
#[must_use]
pub fn active_log_file_path() -> Option<PathBuf> {
    active_log_dir().map(|dir| dir.join(LOG_FILE_NAME))
}

/// 指定ディレクトリを作成したうえで OS のファイルマネージャで開く。
///
/// # Errors
///
/// ディレクトリ作成または OS ファイルマネージャ起動に失敗した場合にエラー文言を返す。
pub fn open_directory_in_os(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir)
        .map_err(|err| format!("フォルダの作成に失敗しました ({}): {err}", dir.display()))?;
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("explorer");
        c.arg(dir);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(dir);
        c
    };
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(dir);
        c
    };
    cmd.spawn()
        .map(|_| ())
        .map_err(|err| format!("フォルダを開けませんでした: {err}"))
}

/// 現在の診断ログフォルダを OS のファイルマネージャで開く。
///
/// # Errors
///
/// ログフォルダの解決・作成・起動に失敗した場合にエラー文言を返す。
pub fn open_log_dir_in_os() -> Result<PathBuf, String> {
    let dir =
        active_log_dir().ok_or_else(|| "ログフォルダの保存先を解決できませんでした".to_owned())?;
    open_directory_in_os(&dir)?;
    Ok(dir)
}

/// 機密情報（環境変数設定 API キー・認証ヘッダ・URL クエリキー・既知プレフィックス）をマスクする。
#[must_use]
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = input.to_owned();
    for env_name in SECRET_ENV_VARS {
        if let Ok(secret) = std::env::var(env_name)
            && secret.len() >= 6
            && out.contains(&secret)
        {
            out = out.replace(&secret, REDACTED);
        }
    }
    for marker in [
        "x-goog-api-key:",
        "x-api-key:",
        "authorization: bearer ",
        "bearer ",
    ] {
        out = redact_after_marker_ci(&out, marker, is_header_secret_delimiter);
    }
    for marker in ["?key=", "&key=", "?api_key=", "&api_key="] {
        out = redact_after_marker_ci(&out, marker, is_query_secret_delimiter);
    }
    redact_known_key_prefixes(&out)
}

fn is_header_secret_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']')
}

fn is_query_secret_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '&' | '"' | '\'' | ',' | ';' | ')' | ']')
}

fn redact_after_marker_ci(input: &str, marker_lower: &str, is_delim: fn(char) -> bool) -> String {
    let lower = input.to_ascii_lowercase();
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_pos) = lower[cursor..].find(marker_lower) {
        let match_start = cursor + rel_pos;
        let value_raw_start = match_start + marker_lower.len();
        if value_raw_start > input.len() || !input.is_char_boundary(value_raw_start) {
            break;
        }
        result.push_str(&input[cursor..value_raw_start]);

        // マーカー直後の空白（例: `x-goog-api-key:   SECRET`）はそのまま保持する
        let mut value_start = value_raw_start;
        for (offset, ch) in input[value_raw_start..].char_indices() {
            if ch == ' ' || ch == '\t' {
                value_start = value_raw_start + offset + ch.len_utf8();
            } else {
                break;
            }
        }
        result.push_str(&input[value_raw_start..value_start]);

        let mut value_end = input.len();
        for (offset, ch) in input[value_start..].char_indices() {
            if is_delim(ch) {
                value_end = value_start + offset;
                break;
            }
        }
        if value_end > value_start {
            result.push_str(REDACTED);
            cursor = value_end;
        } else {
            cursor = value_start;
        }
    }
    result.push_str(&input[cursor..]);
    result
}

fn redact_known_key_prefixes(input: &str) -> String {
    // (prefix, min_body_len, allow_underscore_or_hyphen)
    // hf_ は通常のスネークケース識別子への誤爆を避けるため英数字限定かつ長めを要求する
    const KEY_PREFIX_RULES: &[(&str, usize, bool)] =
        &[("AIza", 12, true), ("sk-", 12, true), ("hf_", 20, false)];

    let mut out = input.to_owned();
    for &(prefix, min_body_len, allow_sep) in KEY_PREFIX_RULES {
        let mut rebuilt = String::with_capacity(out.len());
        let mut cursor = 0;
        while let Some(rel) = out[cursor..].find(prefix) {
            let start = cursor + rel;
            let body_start = start + prefix.len();
            let mut body_len = 0_usize;
            let mut end = body_start;
            for (offset, ch) in out[body_start..].char_indices() {
                let valid = ch.is_ascii_alphanumeric() || (allow_sep && matches!(ch, '_' | '-'));
                if valid {
                    body_len += 1;
                    end = body_start + offset + ch.len_utf8();
                } else {
                    break;
                }
            }
            if body_len >= min_body_len {
                rebuilt.push_str(&out[cursor..start]);
                rebuilt.push_str(REDACTED);
                cursor = end;
            } else {
                rebuilt.push_str(&out[cursor..body_start]);
                cursor = body_start;
            }
        }
        rebuilt.push_str(&out[cursor..]);
        out = rebuilt;
    }
    out
}

fn sanitize_and_truncate_line(input: &str, max_bytes: usize) -> String {
    let mut clean = String::with_capacity(input.len().min(max_bytes.saturating_add(16)));
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                clean.push_str(" \\n ");
            }
            '\n' => clean.push_str(" \\n "),
            c if (c as u32) < 0x20 || c == '\x7f' => clean.push(' '),
            c => clean.push(c),
        }
    }
    if clean.len() <= max_bytes {
        return clean;
    }
    let mut cut = 0_usize;
    for (idx, ch) in clean.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        cut = next;
    }
    clean.truncate(cut);
    clean.push_str("...");
    clean
}

fn format_utc_timestamp(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = i64::try_from(total_secs / 86_400).unwrap_or(0);
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant のアルゴリズムにより UNIX エポックからの経過日数をグレゴリオ暦 `(年, 月, 日)` へ変換する。
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    let month = u32::try_from(m).unwrap_or(1);
    let day = u32::try_from(d).unwrap_or(1);
    (y, month, day)
}

/// サイズローテーション付きファイル出力とメモリ内リングバッファを保持する診断ロガー本体。
#[derive(Debug)]
pub struct DiagnosticLogger {
    log_dir: Option<PathBuf>,
    file_disabled: bool,
    min_level: LogLevel,
    max_file_bytes: u64,
    max_generations: usize,
    recent_lines: VecDeque<String>,
    ring_capacity: usize,
    rotation_backoff_remaining: u32,
}

impl DiagnosticLogger {
    /// 指定設定で診断ロガーを作成する。
    #[must_use]
    pub fn new(
        log_dir: Option<PathBuf>,
        min_level: LogLevel,
        max_file_bytes: u64,
        max_generations: usize,
        ring_capacity: usize,
    ) -> Self {
        Self {
            log_dir,
            file_disabled: false,
            min_level,
            max_file_bytes,
            max_generations,
            recent_lines: VecDeque::with_capacity(ring_capacity.min(RECENT_RING_CAPACITY)),
            ring_capacity,
            rotation_backoff_remaining: 0,
        }
    }

    /// ログイベントを検証・マスク・整形してリングバッファおよびログファイルへ記録する。
    pub fn record(&mut self, level: LogLevel, target: &str, message: &str) {
        if level > self.min_level {
            return;
        }
        let ts = format_utc_timestamp(SystemTime::now());
        let masked = redact_sensitive_text(message);
        let safe_msg = sanitize_and_truncate_line(&masked, MAX_LOG_LINE_BYTES);
        let line = format!("{ts} [{}] [{target}] {safe_msg}", level.as_str());

        if self.ring_capacity > 0 {
            if self.recent_lines.len() >= self.ring_capacity {
                self.recent_lines.pop_front();
            }
            self.recent_lines.push_back(line.clone());
        }

        if self.file_disabled {
            return;
        }
        let Some(dir) = self.log_dir.clone() else {
            return;
        };
        if let Err(err) = self.write_line_to_file(&dir, &line) {
            // ログ書き込み不能でもアプリ本体は継続させ、以後ファイル出力のみ無効化する
            self.file_disabled = true;
            eprintln!(
                "diagnostic logging to file disabled ({}): {err}",
                dir.display()
            );
        }
    }

    /// メモリ内リングバッファの直近ログ行を改行結合で返す。
    #[must_use]
    pub fn recent_text(&self) -> String {
        let mut out = String::new();
        for (idx, line) in self.recent_lines.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        out
    }

    fn write_line_to_file(&mut self, dir: &Path, line: &str) -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let active_path = dir.join(LOG_FILE_NAME);
        let next_bytes = u64::try_from(line.len().saturating_add(1)).unwrap_or(0);
        let current_len = fs::metadata(&active_path).map_or(0, |m| m.len());
        if current_len > 0 && current_len.saturating_add(next_bytes) > self.max_file_bytes {
            if self.max_generations == 0 {
                let mut file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&active_path)?;
                file.write_all(line.as_bytes())?;
                file.write_all(b"\n")?;
                return Ok(());
            }
            if self.rotation_backoff_remaining > 0 {
                self.rotation_backoff_remaining -= 1;
            } else if !rotate_log_files(dir, self.max_generations) {
                // Windows ロック等でリネーム失敗中は毎行 rename を繰り返さない
                self.rotation_backoff_remaining = 64;
            }
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&active_path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        Ok(())
    }
}

fn rotated_file_path(dir: &Path, generation: usize) -> PathBuf {
    let stem = LOG_FILE_NAME.trim_end_matches(".log");
    dir.join(format!("{stem}.{generation}.log"))
}

/// 2 段階リネームでローテーションを実行し、成功時のみ `true` を返す。
///
/// 先に現行ログを一時名へ退避することで、Windows ファイルロック等で退避に失敗した際に
/// 過去世代 `.1.log`〜`.N.log` を押し出して全消失させる不具合を防ぐ。
fn rotate_log_files(dir: &Path, max_generations: usize) -> bool {
    if max_generations == 0 {
        return false;
    }
    let active = dir.join(LOG_FILE_NAME);
    if !active.exists() {
        return true;
    }
    let staging = dir.join(format!("{LOG_FILE_NAME}.rotating"));
    if staging.is_file() {
        let _ = fs::remove_file(&staging);
    }
    if fs::rename(&active, &staging).is_err() {
        return false;
    }

    let oldest = rotated_file_path(dir, max_generations);
    if oldest.exists() {
        let _ = fs::remove_file(&oldest);
    }
    for gen_idx in (2..=max_generations).rev() {
        let src = rotated_file_path(dir, gen_idx - 1);
        let dst = rotated_file_path(dir, gen_idx);
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }
    let _ = fs::rename(&staging, rotated_file_path(dir, 1));
    true
}

/// 診断ロガーとグローバル panic フックを 1 回だけ初期化する。
pub fn init_logging(app_version: &str) {
    let min_level = std::env::var(ENV_LOG_LEVEL)
        .ok()
        .and_then(|v| LogLevel::parse(&v))
        .unwrap_or(LogLevel::Info);
    let log_dir = default_log_dir();

    let _ = LOGGER.get_or_init(|| {
        Mutex::new(DiagnosticLogger::new(
            log_dir.clone(),
            min_level,
            MAX_LOG_FILE_BYTES,
            MAX_LOG_GENERATIONS,
            RECENT_RING_CAPACITY,
        ))
    });

    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            record_panic(info);
            prev_hook(info);
        }));
    });

    let dir_label = log_dir
        .as_deref()
        .map_or_else(|| "none".to_owned(), |p| p.display().to_string());
    log_info(
        "app::startup",
        &format!(
            "sea-movie-creator v{app_version} started (os={}, arch={}, level={}, log_dir={dir_label})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            min_level.as_str(),
        ),
    );
}

fn record_panic(info: &PanicHookInfo<'_>) {
    let thread_name = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_owned();
    let location = info
        .location()
        .map_or_else(|| "unknown".to_owned(), ToString::to_string);
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    };
    let backtrace = Backtrace::force_capture();
    let message = format!(
        "PANIC in thread `{thread_name}` at {location}: {payload} | backtrace: {backtrace}"
    );
    let _ = with_global_logger(|guard| guard.record(LogLevel::Error, "app::panic", &message));
}

/// 指定レベル・ターゲットで診断ログを記録する（未初期化時は no-op）。
pub fn log_event(level: LogLevel, target: &str, message: &str) {
    let _ = with_global_logger(|guard| guard.record(level, target, message));
}

/// `ERROR` レベルの診断ログを記録する。
pub fn log_error(target: &str, message: &str) {
    log_event(LogLevel::Error, target, message);
}

/// `WARN` レベルの診断ログを記録する。
pub fn log_warn(target: &str, message: &str) {
    log_event(LogLevel::Warn, target, message);
}

/// `INFO` レベルの診断ログを記録する。
pub fn log_info(target: &str, message: &str) {
    log_event(LogLevel::Info, target, message);
}

/// `DEBUG` レベルの診断ログを記録する。
pub fn log_debug(target: &str, message: &str) {
    log_event(LogLevel::Debug, target, message);
}

/// 直近の診断ログスナップショットを改行区切り文字列として返す。
#[must_use]
pub fn recent_logs_text() -> String {
    with_global_logger(|guard| guard.recent_text()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_log_dir_respects_env_exe_and_cwd_priority() {
        let exe = Path::new("/opt/sea/bin");
        let cwd = Path::new("/work/project");

        assert_eq!(
            resolve_log_dir_from(Some(" /custom/logs "), Some(exe), Some(cwd)),
            Some(PathBuf::from("/custom/logs"))
        );
        assert_eq!(
            resolve_log_dir_from(Some("   "), Some(exe), Some(cwd)),
            Some(exe.join("logs"))
        );
        assert_eq!(
            resolve_log_dir_from(None, None, Some(cwd)),
            Some(cwd.join("logs"))
        );
        assert_eq!(resolve_log_dir_from(None, None, None), None);
    }

    #[test]
    fn redact_sensitive_text_masks_headers_queries_and_key_prefixes() {
        let raw = "x-goog-api-key: secret_google_value, Authorization: Bearer my_bearer_token \
                   https://example.com?key=url_secret_1&foo=bar&api_key=url_secret_2 \
                   AIzaSyDummySecret1234567890 sk-proj-1234567890abcdef \
                   hf_AbCdEfGhIjKlMnOpQrStUvWxYz12345678 hf_model_cache_dir_v1";
        let masked = redact_sensitive_text(raw);
        assert!(!masked.contains("secret_google_value"));
        assert!(!masked.contains("my_bearer_token"));
        assert!(!masked.contains("url_secret_1"));
        assert!(!masked.contains("url_secret_2"));
        assert!(!masked.contains("AIzaSyDummySecret1234567890"));
        assert!(!masked.contains("sk-proj-1234567890abcdef"));
        assert!(!masked.contains("hf_AbCdEfGhIjKlMnOpQrStUvWxYz12345678"));
        assert!(masked.contains("hf_model_cache_dir_v1"));
        assert!(masked.contains("foo=bar"));
        assert!(masked.contains(REDACTED));
    }

    #[test]
    fn sanitize_and_truncate_line_preserves_utf8_boundaries() {
        let input = "あいうえお\nかきくけこ";
        let out = sanitize_and_truncate_line(input, 10);
        assert!(out.is_char_boundary(out.len()));
        assert!(out.ends_with("..."));
        assert!(!out.contains('\n'));
        assert_eq!(
            sanitize_and_truncate_line("frame=1\rframe=2\x7fend", 100),
            "frame=1 \\n frame=2 end"
        );
    }

    #[test]
    fn format_utc_timestamp_formats_epoch_and_known_date() {
        assert_eq!(format_utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let known = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        assert_eq!(format_utc_timestamp(known), "2023-11-14T22:13:20.000Z");
    }

    #[test]
    fn diagnostic_logger_rotates_files_filters_level_and_caps_ring_buffer()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!(
            "sea_logging_rotate_test_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let _ = fs::remove_dir_all(&temp_dir);

        let mut logger = DiagnosticLogger::new(Some(temp_dir.clone()), LogLevel::Info, 120, 3, 2);
        logger.record(LogLevel::Debug, "test", "filtered out debug message");
        assert_eq!(logger.recent_text(), "");

        for idx in 0..8 {
            logger.record(
                LogLevel::Info,
                "export::runner",
                &format!("milestone {idx}: frame progress payload text"),
            );
        }

        let recent = logger.recent_text();
        assert_eq!(recent.lines().count(), 2);
        assert!(recent.contains("milestone 7"));
        assert!(!recent.contains("milestone 0"));
        assert!(temp_dir.join(LOG_FILE_NAME).exists());
        assert!(rotated_file_path(&temp_dir, 1).exists());
        assert!(rotated_file_path(&temp_dir, 2).exists());
        assert!(rotated_file_path(&temp_dir, 3).exists());
        assert!(!rotated_file_path(&temp_dir, 4).exists());

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn diagnostic_logger_truncates_when_max_generations_is_zero()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!(
            "sea_logging_truncate_test_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let _ = fs::remove_dir_all(&temp_dir);

        let mut logger = DiagnosticLogger::new(Some(temp_dir.clone()), LogLevel::Info, 120, 0, 10);
        for idx in 0..5 {
            logger.record(
                LogLevel::Info,
                "export::runner",
                &format!("truncate test {idx}: some repeated content payload"),
            );
        }
        assert!(temp_dir.join(LOG_FILE_NAME).exists());
        assert!(!rotated_file_path(&temp_dir, 1).exists());
        let len = fs::metadata(temp_dir.join(LOG_FILE_NAME))?.len();
        assert!(
            len <= 120,
            "expected truncated file <= 120 bytes, got {len}"
        );

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn rotate_log_files_preserves_history_when_active_rename_fails()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp_dir = std::env::temp_dir().join(format!(
            "sea_logging_lock_test_{}_{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir)?;

        fs::write(temp_dir.join(LOG_FILE_NAME), "active_content")?;
        for gen_idx in 1..=3 {
            fs::write(
                rotated_file_path(&temp_dir, gen_idx),
                format!("gen_{gen_idx}"),
            )?;
        }
        // staging パスに非空ディレクトリを置くことで OS 非依存で active -> staging リネームを失敗させる
        let staging_dir = temp_dir.join(format!("{LOG_FILE_NAME}.rotating"));
        fs::create_dir_all(&staging_dir)?;
        fs::write(staging_dir.join("blocker"), "x")?;

        assert!(!rotate_log_files(&temp_dir, 3));
        for gen_idx in 1..=3 {
            let text = fs::read_to_string(rotated_file_path(&temp_dir, gen_idx))?;
            assert_eq!(text, format!("gen_{gen_idx}"));
        }

        let _ = fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn reentrancy_guard_skips_nested_same_thread_entry() {
        let outer = ReentrancyGuard::try_enter();
        assert!(outer.is_some());
        assert!(ReentrancyGuard::try_enter().is_none());
        drop(outer);
        assert!(ReentrancyGuard::try_enter().is_some());
    }
}
