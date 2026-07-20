# agmsg-tui

`agmsg` の team、member、room、送信、live tail、既読化と Phase 2 の運用 audit をターミナル内で扱います。SQLite は常に read-only 接続し、送信は `send.sh`、既読化は `inbox.sh` に委譲します。identity reset は安全のためコマンド表示だけで、TUI からは実行しません。

## Build and run

```bash
cargo build --release
./target/release/agmsg-tui
```

既定値は以下です。CLI option または同名の環境変数で上書きできます。

- DB: `~/.agents/skills/agmsg/db/messages.db` (`--db` / `AGMSG_DB`)
- teams: `~/.agents/skills/agmsg/teams` (`--teams-dir` / `AGMSG_TEAMS_DIR`)
- scripts: `~/.agents/skills/agmsg/scripts` (`--scripts-dir` / `AGMSG_SCRIPTS_DIR`)
- audit: `~/bin/agmsg-audit` (`--audit-script` / `AGMSG_AUDIT`)
- reports: `~/tmp` (`--report-dir` / `AGMSG_REPORT_DIR`)

実DBの read-only 診断:

```bash
./target/release/agmsg-tui --diagnose
```

## Keys

- `j` / `k`, `g` / `G`: 移動・room scroll
- `Tab` / `Shift-Tab`: teams → members → room の focus 切替
- `Enter`: teamを開く / 2KB超messageを展開
- `c`: composer
- `r` / `R`: 選択messageのrecipient / team全recipientを `inbox.sh` で既読化
- `/`: body/from/to のインクリメンタル検索、`Enter`で先頭hit、`n` / `N`で次/前hit
- `y`: 選択messageの全文をOSC 52（macOSでは`pbcopy`にもfallback）でclipboardへコピー
- `X`: 選択messageのfold/unfold
- MEMBER: `Enter`で宛先指定composer、`I`でinfo、`F`でfilter、`M`で既読化
- `Ctrl-A` / `a`: audit dashboard を開く
- `?`: help
- `q`: 即時終了。Mainの`Esc`はsearch/filter/popupの解除専用
- composer: `Tab`でfrom、`Shift-Tab`でtoを切替、`Ctrl-S`で送信、`Esc`で下書き保存、`Ctrl-K`で下書き消去
- composer: 2048B超で黄、4096B超で赤の警告（送信はblockしない）
- audit: `R`でrefresh、`h`/`l`でteam matrix切替、`j`/`k`でaction選択
- audit: `D`でzombie reset command表示、`M`でstale unreadを`inbox.sh`経由で既読化
- audit: `Enter`で詳細、`E`で`~/tmp/agmsg-report-<YYYYMMDD-HHMM>.md`へexport、`Ctrl-A`/`Tab`でmainへ戻る
- audit: 表示中は60秒ごとに非同期auto-refresh（手動refreshとの重複実行を抑止）

tmux越しのOSC 52を使う場合は、tmux 3.3+で`set -g allow-passthrough on`を設定してください。

## Stop / recovery

通常は `q` で終了します。`Esc`は解除専用です。応答しない場合は `Ctrl-C` で停止してください。通常終了・エラー・panic のいずれでも raw mode と alternate screen を復帰します。

## Scope

Phase 1〜6として、audit dashboard、room可読性改善、syntax highlight、in-memory検索、draft保持、OSC 52 yankを実装しています。PTY spawn、burst alert、全DB検索は対象外です。
