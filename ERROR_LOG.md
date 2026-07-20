# Error log

## 2026-07-20: Phase 6 PTY clipboard確認でpbcopyがexit 1

- Command: release binaryをPTY起動し、Roomで`y`を入力。
- Error: OSC 52シーケンス出力後、sandbox内の`pbcopy`がexit status 1。
- Cause: 実行環境からmacOS pasteboard serviceへ接続できないため。OSC 52出力自体は成功。
- Fix: fallbackをbest-effort化し、pbcopy失敗がOSC 52の成功結果を上書きしないよう修正。実pasteboard反映はdeviationとして報告する。

## 2026-07-20: Phase 6 clipboard確認用tmux socketの作成拒否

- Command: `tmux -L agmsg-phase6 new-session ...`
- Error: `/private/tmp/tmux-503/agmsg-phase6` の作成が `Operation not permitted`。
- Cause: tmuxの既定socketディレクトリがsandboxの書き込み対象外として扱われた。
- Retry: `TMUX_TMPDIR`と明示`-S` socketの双方を許可済みパスへ指定したが、UNIX socket作成自体が同じ理由で拒否された。
- Fix: release binaryを直接PTY起動して`pbcopy` fallbackをend-to-end確認し、tmux/mosh経路はdeviationとして報告する。

## 2026-07-20: Phase 6 help snapshot のタイトル期待値不一致

- Command: `cargo test`
- Error: `help_snapshot_covers_phase_six_keys_and_draft_at_80_by_24` が旧タイトル文字列を期待して失敗。
- Cause: helpタイトルをMain文脈が明確な表記へ変更した際、assertionの文字列更新が漏れた。
- Fix: TestBackendの実表示 `Main Esc=clear only | q=quit` に期待値を合わせた。

## 2026-07-20: agmsg連絡文のshell quotingミス

- Command: `send.sh` のmessage引数にbacktick付きgit例を含めた。
- Error: 意図せずcommand substitutionされ、ops-hubの`.git/FETCH_HEAD`更新がsandboxに拒否された。
- Impact: sandbox拒否によりrepository変更なし。連絡文のcommand部分だけ欠落した。
- Fix: backtickを含まないplain textで即時再送した。

## 2026-07-20: tokio interval の Clippy 指摘

- Command: `cargo clippy --offline -- -D warnings`
- Error: audit auto-refresh 判定の nested `if` が `collapsible_if`。
- Cause: interval tick と Audit screen 判定を分けていた。
- Fix: 2条件を単一 `if` に統合。

## 2026-07-20: Audit 大表示後の snapshot assertion 不一致

- Command: `cargo test --offline`
- Error: `ui::tests::audit_renders_at_80_by_24` が旧 `TOTAL 83/100` 文言を期待。
- Cause: total score を3行の大表示に変更したため。
- Fix: `/100`、`10 AXES`、`PAIR MATRIX`、`ACTIONS` の領域単位 assertion に更新。

## 2026-07-20: Phase 2 統合後の rustfmt 差分

- Command: `cargo fmt -- --check`
- Error: `app.rs` と `main.rs` に formatter 差分。
- Cause: 並行変更統合後の改行・import順。
- Fix: `cargo fmt` を適用してから品質ゲートを再実行する。

## 2026-07-20: Phase 2 パッチ適用とテスト列挙の入力ミス

- Command: `apply_patch` / `rg` による作業確認
- Error: 一括パッチの hunk 境界不正、および test attribute 検索の正規表現不正。
- Cause: 複数ファイルの patch 区切りと bracket escape の誤り。
- Fix: ファイル単位の patch と `cargo test -- --list` に切り替えた。ソース変更前の失敗で機能影響なし。

## 2026-07-20: Phase 2 初回 cargo check の参照型不一致

- Command: `cargo check --offline`
- Error: pair matrix 描画の `&String` / `String` 比較で `E0277`
- Cause: 可視列が `Vec<&String>` のため iterator item が二重参照になっていた。
- Fix: 比較時に一段だけ dereference するよう修正。

## 2026-07-20: Phase 2 初回 clippy の needless borrow

- Command: `cargo clippy --offline -- -D warnings`
- Error: `exec.rs` の `&Path` をさらに参照していた。
- Fix: `ensure_script_exists(script_path)` へ修正。

## 2026-07-20: 指定リポジトリパスの初期化失敗

- Command: `cargo init --bin /Users/remma/dev/agmsg-tui`
- Error: `.git` 作成時に `Operation not permitted`
- Cause: 実行環境の書き込み許可が `/Users/remma/dev/ops-hub` 配下に限定され、指定先が許可外。
- Workaround: `/Users/remma/dev/ops-hub/shared/results/codex/agmsg-tui` に独立 git repository として実装を継続。

## 2026-07-20: crates.io index 更新失敗

- Command: `cargo test`
- Error: `Could not resolve host: index.crates.io`
- Cause: 実行環境のネットワーク制限。
- Workaround: 既存の Cargo registry cache を repository 内の gitignore 済み `CARGO_HOME` に複製し、`--offline` で検証する。

## 2026-07-20: ratatui 0.29.0 cache 不足

- Command: `cargo test --offline`
- Error: `failed to download ratatui v0.29.0`
- Cause: 指定versionのregistry metadataはあるがcrate本体がローカルcacheに無く、networkも利用不可。
- Workaround: API互換の確認と品質ゲートを完遂するため、ローカルcache済みの `ratatui 0.28.1` を使用。要件との差分として完了報告する。
