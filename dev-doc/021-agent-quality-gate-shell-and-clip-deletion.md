# 021 AI 品質ゲート UX・一括クリップ削除・シェル実行＆フォント導入ツール設計書

- **ステータス**: Draft
- **作成日**: 2027-01-02
- **更新日**: 2027-01-02
- **関連ドキュメント**: [`README.md`](README.md), [`019-ai-movie-quality.md`](019-ai-movie-quality.md), [`completed/018-agent-harness-bulk-edit-and-selective-audit.md`](completed/018-agent-harness-bulk-edit-and-selective-audit.md), [`completed/020-export-stability-and-debug-logging.md`](completed/020-export-stability-and-debug-logging.md)

## 1. 概要・目的

実運用（`v0.1.2`）で `Agent:Director` および単発モード双方で以下の 3 つの課題が顕在化した。

1. **字幕品質ゲートの過剰ブロックと UX 悪化（Part A）**
   - 構成コンパイラ（`src/ai/blueprint.rs`）が字幕を `y = canvas_h * 0.36`・`max_width_px: None`（既定全幅折り返し）で生成する一方、品質検査（`src/ai/quality_review.rs`）が上下左右 6% 安全マージンで一括 `Required` ブロックするため、フォントを `+10px` しただけで 49 件が一斉に適用保留になった。
   - しかも品質ゲート違反時に 318k tok 消費した提案が破棄され、同一エラー文が「チャット履歴・赤いエラーカード・下部ステータスバー」の 3 箇所に重複表示されていた。
2. **不要・競合クリップ削除とフォント導入の自律手段不足（Part B）**
   - `subtitle_overlap` 解消等で既存オブジェクトを削除しながら再編集する際、一括削除ホストツールがなく、また `sea-agent-director` のシステムプロンプトにも `check_draft_quality` 事前実行や削除修復の誘導が不足していた。
   - Web フォント（Google Fonts）導入用の内部関数 `install_google_font_for_subtitles` は既に存在するが、AI から呼び出せるツールとして公開されていなかった。
3. **ローカルファイル参照・外部操作のためのシェル実行手段不足（Part C）**
   - 添付フォルダ内のメモ参照・テキスト解析・Web からのフォント取得や確認等を柔軟に行うため、危険度分類と 3 段階承認モード（自動 / 安全時に聞く / 毎回聞く）を備えた PowerShell / コマンドプロンプト実行ツールが必要である。

## 2. スコープ

### 対象（In Scope）
- **Part A（字幕安全領域・品質ゲート UX 改善）**:
  - `src/ai/blueprint.rs` の初期字幕 `max_width_px` 明示設定・Y 位置調整
  - `src/ai/quality_review.rs` の `subtitle_overflow` 2 段階判定（画面完全外=`Required`、安全マージン内軽微超過=`Advisory`）
  - `src/ui/ai_chat_panel.rs` の品質ゲート違反時 `pending_proposal` 保持（「警告を確認して強制適用」＋「再修正指示」導線）および 3 重エラー表示の解消
- **Part B（一括削除・フォント導入・Agent 自律修復）**:
  - ホストツール `batch_delete_clips`（保護クリップ尊重・`dry_run` 対応）
  - ホストツール `install_google_font`（既存 `install_google_font_for_subtitles` をラップ）
  - `plugins_src/sea-agent-director`（プラグイン）のシステムプロンプト強化（`check_draft_quality` 事前実行と競合削除／再配置修復）
- **Part C（3 段階承認モード付きシェル実行ツール）**:
  - ホストツール `run_shell_command`（PowerShell / cmd、静的危険度分類 `classify_shell_command`、3 段階承認モード `ShellExecutionApprovalMode`）
  - （任意併設検討）許可フォルダ限定テキスト閲覧ツール `list_folder_files` / `read_text_file`
  - `AgentRuntimeSettings` 拡張・AI 設定モーダル UI 設定・`lang/ja.json` / `lang/en.json` 更新

### 対象外（Out of Scope）
- 管理者権限昇格（UAC / `sudo`）を伴う操作
- 常駐バックグラウンドデーモン・サービス起動
- OS レジストリ変更やシステム領域の破壊的操作

## 3. 要件・制約

### 機能要件
- **FR-A1**: 構成コンパイラ生成の初期字幕が安全領域内に余裕を持って収まり、通常の `+10px` 拡大指示で全件ブロックされないこと。
- **FR-A2**: 必須品質ゲート違反時でも提案を破棄せず `pending_proposal` として保持し、ユーザーが「警告を確認して適用」または「修正を指示」を選択できること。
- **FR-A3**: 同一エラー本文の 3 重重複表示を解消し、下部ステータスバーは 1 行の要約に統一すること。
- **FR-B1**: `batch_delete_clips` が指定 ID／レイヤー名／時間帯等の条件で不要・重複クリップを `DraftSandbox` 上から安全に一括削除でき、`ManualEditProtection` の保護クリップやロック済みレイヤーを誤削除しないこと。
- **FR-B2**: `install_google_font` により Google Fonts ファミリを取得・登録し、即座に字幕レンダラ・品質計測で利用できること。
- **FR-B3**: `sea-agent-director` がフォローアップ編集完了前に `check_draft_quality` を呼び出し、必須違反があれば削除・移動・縮小等で自律修復してから提案を返すこと。
- **FR-C1**: `run_shell_command` は設定画面で以下 3 モードを切り替え可能とする。
  1. **自動モード（`auto_safe`）**: 危険操作以外は自動実行し、高リスク操作は承認カードで確認（`Blocked` は常に拒否）。
  2. **安全時に聞くモード（`ask_on_risky`）**: 読み取り専用の安全コマンドは自動実行し、書き込み・ネットワーク・変更系は承認カードで確認。
  3. **毎回聞くモード（`always_ask`）**: すべてのコマンド実行前に承認カードでコマンド全文・作業フォルダ・危険度を表示して確認。

### 非機能要件・セキュリティ制約
- **環境変数隔離**: 子シェル起動時に `GEMINI_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, `HF_TOKEN` を `env_remove` して API キー漏洩を防止する。
- **実行制限**: 既定タイムアウト `30` 秒（上限 `120` 秒）、`stdout` / `stderr` 各 `64 KiB`（UTF-8 境界安全切り詰め）、Windows は `CREATE_NO_WINDOW` でコンソール点滅を防ぐ。
- **文字コード**: Windows PowerShell では `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;`、cmd では `chcp 65001 >nul &` 等で日本語文字化けを抑制する（必要に応じて CP932 フォールバック）。
- **監査ログ**: 実行したコマンド・承認モード・判定危険度・終了コード・経過時間を `src/core/logging.rs`（`redact_sensitive_text` 経由）へ記録する。
- **安全境界**: `Cargo.toml` の `unsafe_code = "deny"` を維持する。

## 4. アーキテクチャ / 設計詳細

### 用語・責務区分
- **機能モジュール（`src/*` 本体組込）**:
  - `src/ai/blueprint.rs`, `src/ai/quality_review.rs`, `src/ai/bulk_edit.rs`（`batch_delete_clips`）, `src/ai/shell_tool.rs`（新規: 危険度分類・承認連携・子プロセス実行）, `src/ai/toolbox.rs`, `src/ai/provider.rs`（`AgentRuntimeSettings`）, `src/media/subtitle_renderer.rs`, `src/ui/ai_chat_panel.rs`, `src/ui/ai_settings_modal/`
- **プラグイン（別プロセス）**:
  - `plugins_src/sea-agent-director/src/director.rs`: システムプロンプト更新による事前品質検査・競合削除・修復ループ誘導。

### Part A: 品質ゲート判定と保留・強制適用フロー
- **`blueprint.rs`**: 初期字幕に `max_width_px: Some((canvas_w * 0.86).round() as u32)` を付与し、Y 位置も `canvas_h * 0.34` 前後へ調整して下端余白を確保する。
- **`quality_review.rs`**: `SubtitleOverflow` を以下に 2 段階化する。
  - **画面外はみ出し（`canvas_rect` 逸脱）**: `QualitySeverity::Required`（必須ブロック対象）
  - **安全マージン（6%）内での軽微はみ出し**: `QualitySeverity::Advisory`（警告のみ・適用可）
- **保留・強制適用フロー**:
```mermaid
flowchart LR
    A["AI 編集提案生成"] --> B["事前検証 / check_draft_quality"]
    B -->|違反なし| C["適用 (Manual承認 / Autopilot自動)"]
    B -->|Required 違反あり| D["pending_proposal へ保留保存"]
    D --> E["警告カード表示 (破棄しない)"]
    E --> F["警告を確認して強制適用 (1-click Undo可)"]
    E --> G["修正を続けて指示"]
    E --> H["提案を破棄"]
```

### Part B: 一括削除・Google Fonts 導入・Director 誘導
- **`batch_delete_clips`**: `clip_ids` / `layer_names` / `name_prefixes` / `time_range_frames` / `kinds` フィルタと `dry_run: bool` を備え、`DraftSandbox` から削除予定クリップ数・保護によりスキップされた件数を返す。
- **`install_google_font`**: 既存の `src/media/subtitle_renderer.rs::install_google_font_for_subtitles(family)` を呼び出し、登録完了後にフォントファミリ名とキャッシュ保存先を返す。
- **`sea-agent-director`**: `build_followup_system_prompt` に以下を明記する。
  - 編集完了前に `check_draft_quality` を呼び出し、`subtitle_overlap` / `subtitle_overflow` が出た場合は `batch_delete_clips`・`batch_update_subtitles`・`apply_scene_layout` で自律修正してから `validate_draft_plan` を通す。
  - 字幕拡大や再構成で不要になった古い重複クリップは明示的に削除する。

### Part C: シェル実行ツール (`run_shell_command`) と 3 段階承認マトリクス

#### 危険度分類 (`ShellCommandRisk`)
| 分類 | 代表例 | 判定基準（静的解析） |
| --- | --- | --- |
| `ReadOnlySafe` | `Get-ChildItem`, `Get-Content`, `Select-String`, `dir`, `type`, `findstr`, `Test-Path`, `Get-Item` | 読み取り専用コマンドレットのみで構成され、出力リダイレクト・書き込み・ネットワーク・実行系・許可外危険パスを含まない |
| `ModerateMutation` | 許可フォルダ内のファイル作成/コピー/移動、`Invoke-WebRequest`（フォント ZIP 取得等）、`Expand-Archive`、パッケージ/フォント展開 | ファイル変更・ネットワーク通信・スクリプト実行を伴うが破壊的コマンドを含まない |
| `HighRisk` | `Remove-Item -Recurse`, `del /s`, `rmdir /s`, `Invoke-Expression` (`iex`), `-EncodedCommand`, 許可フォルダ外への書き込み、レジストリ操作、システムフォルダ操作 | 削除・難読化・動的評価・許可範囲外変更・外部任意バイナリ実行を含む |
| `Blocked` | `format`, `diskpart`, `shutdown`, `Restart-Computer`, `vssadmin`, フォークボム、OS 資格情報・`settings/` 配下 API キー読み取り | いかなる承認モードでも無条件拒否 |

#### 承認モード × 危険度マトリクス
| モード (`ShellExecutionApprovalMode`) | `ReadOnlySafe` | `ModerateMutation` | `HighRisk` | `Blocked` |
| --- | --- | --- | --- | --- |
| `auto_safe`（自動モード） | 自動実行 | 自動実行 | **ユーザー承認** | 拒否 |
| `ask_on_risky`（安全時に聞くモード） | 自動実行 | **ユーザー承認** | **ユーザー承認** | 拒否 |
| `always_ask`（毎回聞くモード） | **ユーザー承認** | **ユーザー承認** | **ユーザー承認** | 拒否 |

> 注: `untrusted_folder_notes` 由来のプロンプトインジェクション対策として、承認カードには「コマンド全文」「シェル種別」「作業フォルダ」「危険度バッジ」「推定影響」を明示表示する。

## 5. インターフェース / API 仕様

### `AgentRuntimeSettings` 拡張案（`src/ai/provider.rs`・後方互換 `#[serde(default)]`）
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellExecutionApprovalMode {
    /// 危険操作以外は自動実行する。
    AutoSafe,
    /// 安全な読み取り専用操作のみ自動実行し、変更・ネットワーク・高リスク操作で確認する。
    #[default]
    AskOnRisky,
    /// すべてのコマンド実行前に毎回確認する。
    AlwaysAsk,
}
```
追加フィールド案:
- `pub shell_approval_mode: ShellExecutionApprovalMode`
- `pub shell_timeout_secs: u64`（既定 `30`、範囲 `5..=120`）

### 新規ホストツール一覧
1. **`batch_delete_clips`**（`DraftMutation`）
   - 入力: `{ clip_ids?: string[], layer_names?: string[], name_prefixes?: string[], start_frame?: number, end_frame?: number, kinds?: ("image"|"video"|"subtitle"|"audio")[], dry_run?: boolean }`
   - 出力: `{ deleted_count, deleted_clip_ids, skipped_protected_ids, skipped_locked_ids }`
2. **`install_google_font`**（`ExternalSideEffect`）
   - 入力: `{ family: string }`
   - 出力: `{ family, saved_path, status }`
3. **`run_shell_command`**（`ExternalSideEffect`・承認ゲート連携）
   - 入力: `{ command: string, shell?: "powershell" | "cmd", working_dir?: string, timeout_secs?: number }`
   - 出力: `{ exit_code, timed_out, stdout, stderr, truncated, shell, risk_level, approval_mode }`
4. （任意併設）**`list_folder_files` / `read_text_file`**（`ReadOnly`・`AllowedFolderScope` 限定）

## 6. エラーハンドリング・エッジケース

- **シェル未導入 / 起動失敗**: Windows では `pwsh` → `powershell.exe`、cmd は `cmd.exe`。非 Windows 環境では利用可能なシェル判定を行い明確なエラーメッセージを返す。
- **タイムアウト**: 指定秒数超過時は子プロセスを強制終了（`kill` + `wait`）し、`timed_out: true` とそこまでの出力を返す。
- **大量出力**: `stdout` / `stderr` を各 `64 KiB` で打ち切り、UTF-8 境界を維持して `truncated: true` を立てる。
- **強制適用の安全性**: 品質ゲート警告を承知で強制適用した場合でも通常の `CommandDispatcher` コマンドとして履歴に積むため、既存の 1-click Undo で即座に元へ戻せる。
- **保護クリップ削除**: `ManualEditProtection.protected_clip_ids` やロック済みレイヤー内のクリップは削除せず `skipped_protected_ids` / `skipped_locked_ids` へ報告する。
- **重複エラー表示**: チャット履歴・エラーバナー・ステータスバーの役割を分離し、詳細本文は 1 箇所のみに表示する。

## 7. テスト計画・受け入れ基準

### 単体テスト
- `src/ai/blueprint.rs` / `src/ai/quality_review.rs`: 初期字幕が安全領域内に収まり `+10px` 拡大でも `Required` ブロックされないこと、画面外完全逸脱のみ `Required` になること。
- `src/ai/bulk_edit.rs`: `batch_delete_clips` の `dry_run`、フィルタ条件、保護クリップ・ロックレイヤーのスキップ検証。
- `src/ai/shell_tool.rs`:
  - `classify_shell_command` が `ReadOnlySafe` / `ModerateMutation` / `HighRisk` / `Blocked` を正しく分類すること（パイプ・`-EncodedCommand`・`iex`・`Remove-Item -Recurse`・`settings/` アクセス含む）。
  - 3 つの `ShellExecutionApprovalMode` × 4 危険度の判定マトリクスが全通り期待通りであること。
  - API キー環境変数が子プロセスへ継承されないこと。
  - タイムアウト強制終了と 64 KiB UTF-8 境界切り詰めが機能すること。
- `src/ui/ai_chat_panel.rs`: 品質ゲート違反時に `pending_proposal` が破棄されず保持され、強制適用・破棄が正しく動作すること。

### 完了条件（Definition of Done）
- `scripts/pre-pr.ps1` 全項目パス（警告・エラー 0）
- 実装完了後、本設計書を `Implemented` に更新して `dev-doc/completed/` へ移動し、`dev-doc/README.md` と相対リンクを更新

## 8. 未決事項・検討メモ（Open Questions）

- [ ] `ShellExecutionApprovalMode` の初期デフォルト値を `AskOnRisky`（安全時に聞く）にするか、`AlwaysAsk`（毎回聞く）または `AutoSafe`（自動）にするか
- [ ] Web からのフォント導入は専用ツール `install_google_font`（Google Fonts）を優先しつつ、任意配布サイトからのフォント導入を `run_shell_command` 経由の確認付きで許可するか
- [ ] `effective_subtitle_wrap_width` の `max_width_px: None` 時の既定幅自体を安全幅（例: `88%`）へ変更するか、`blueprint.rs` 生成時のみ `max_width_px` を明示設定して既存プロジェクト互換を厳守するか
- [ ] `run_shell_command` に加えて、軽量・高速な `AllowedFolderScope` 限定の専用読み取りツール（`list_folder_files` / `read_text_file`）も併設するか
