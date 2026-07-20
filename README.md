# agmsg-tui

`agmsg` の team、member、room、送信、live tail、既読化と、Phase 2 S-1 audit ダッシュボードをターミナル内で扱います。SQLite は常に read-only 接続し、送信は `send.sh`、既読化は `inbox.sh` に委譲します。

## Build and run

```bash
cargo build --release
./target/release/agmsg-tui
```

既定値は以下です。CLI option または同名の環境変数で上書きできます。

- DB: `~/.agents/skills/agmsg/db/messages.db` (`--db` / `AGMSG_DB`)
- teams: `~/.agents/skills/agmsg/teams` (`--teams-dir` / `AGMSG_TEAMS_DIR`)
- scripts: `~/.agents/skills/agmsg/scripts` (`--scripts-dir` / `AGMSG_SCRIPTS_DIR`)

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
- `Ctrl-A`: main / audit ダッシュボード切替
- audit: `R`で `~/bin/agmsg-audit --json` を再実行（60秒ごとに自動更新）
- `?`: help
- `q` / `Esc`: 終了
- composer: `Tab`でfrom、`Shift-Tab`でtoを切替、`Ctrl-S`で送信、`Esc`で取消

## Stop / recovery

通常は `q` または `Esc` で終了します。応答しない場合は `Ctrl-C` で停止してください。通常終了・エラー・panic のいずれでも raw mode と alternate screen を復帰します。

## Scope

Phase 1 と Phase 2 S-1 audit ダッシュボードのみを実装しています。S-2 pair matrix、S-3 zombie list、S-4 search/filter、S-5 body preflight、burst、stats export、PTY spawn、FTS、theme は含みません。
