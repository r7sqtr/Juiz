# Juiz

macOS 向けのデータベースクライアントです。MySQL / MariaDB / PostgreSQL に対応し、Rust と [GPUI](https://www.gpui.rs/)（[gpui-kit](https://crates.io/crates/gpui-kit)）で書かれています。

## 主な機能

- 接続: MySQL / MariaDB / PostgreSQL。TLS、SSH トンネル、AWS SSM Session Manager 経由の接続
- 接続ごとのセーフモード（書き込み前に確認／読み取り専用）とタグ色
- SQL エディタ: シンタックスハイライト、補完、整形、複数タブ、実行履歴、Vim キーバインド（キーは設定で変更可）
- テーブル: 閲覧・絞り込み・セル編集（変更内容を SQL で確認してから適用）、構造の編集
- エクスポート（CSV / TSV / JSON / SQL INSERT / Markdown）、CSV インポート
- ダンプとリストア: テーブルごと・オブジェクト種別ごとに「構造」「データ」を選んでダンプ
- プロセスリスト、インスペクタ
- 英語 / 日本語 UI

## 動作環境

- macOS 15 以降
- 配布しているビルドは Apple Silicon（arm64）のみ
- SSH トンネルはシステムの `ssh`、AWS SSM 経由の接続は AWS CLI と Session Manager プラグインを使用

## インストール（リリース版）

[Releases](../../releases) から `Juiz-<version>-macos-arm64.zip` を取得します。リリースに SHA-256 が載っている場合は、展開する前に一致を確かめてください。

```bash
shasum -a 256 Juiz-<version>-macos-arm64.zip
```

展開した `Juiz.app` を `/Applications` に移動します。配布ビルドは Apple の公証（notarization）を受けていないため、初回起動時に Gatekeeper にブロックされます。「システム設定 > プライバシーとセキュリティ」の「このまま開く」で開いてください。配布元を確かめられないファイルは開かず、ソースからビルドしてください。

## データの保存場所

| 内容 | 場所 |
|---|---|
| 接続設定・履歴・設定 | `~/Library/Application Support/Juiz` |
| パスワード（DB / SSH） | macOS キーチェーン（サービス名 `local.juiz.app`） |
| クラッシュログ | `~/Library/Logs/Juiz` |

履歴とクエリタブには、実行・入力した SQL がそのまま残ります。`IDENTIFIED BY` や `PASSWORD` などに続くパスワードは `'***'` に置き換えて保存しますが、表のデータとして書いた値は残ります。接続を削除すると、その接続の履歴とクエリタブも消えます。

旧名称 Cervus のデータ（`~/Library/Application Support/Cervus-GPUI` とキーチェーンのサービス `local.cervus.gpui`）が残っている場合は、初回起動時に Juiz の保存場所へ移します。

## 接続の安全性

- 他のコンピューターへ直接つなぐ新しい接続は、TLS でサーバー証明書を確認します。社内の認証局を使うサーバーは、接続設定で CA 証明書ファイルを指定してください。
- 「暗号化のみ」はサーバーを確認しないため、なりすましを防げません。
- セーフモードは誤操作を減らすためのもので、権限の代わりにはなりません。本番の DB には、DB 側で必要な権限だけを付けたユーザーで接続してください。

脆弱性の連絡方法は [SECURITY.md](SECURITY.md) にあります。

## ソースからのビルド

必要なもの:

- Rust（stable、edition 2024）
- Xcode（アプリアイコンのコンパイルに `actool` を使用。無い場合は `.icns` のアイコンで代替）

```bash
make build   # cargo build --release -p juiz
make app     # dist/Juiz.app を作成して署名
make run     # make app の後に起動
```

`make app` はキーチェーンに `Juiz Local Signing` というコード署名用の証明書があればそれで署名し、無ければアドホック署名します。`SIGN_IDENTITY` で任意の署名 ID を指定できます。自己署名の証明書で署名しておくと、再ビルドのたびにキーチェーンへのアクセス許可を求められることがなくなります（キーチェーンアクセス > 証明書アシスタント > 証明書を作成、種類は「コード署名」）。

## テスト

```bash
make test    # 単体テスト
make itest   # Docker 上の DB・SSH サーバーを使う結合テストを含む
```

結合テストの前に、テスト用の秘密情報を生成して Docker の環境を起動します（`docker/secrets/` は Git 管理外です）。

```bash
mkdir -p docker/secrets
openssl rand -hex 16 > docker/secrets/test-db-password
ssh-keygen -t ed25519 -N '' -C juiz-test -f docker/secrets/ssh-test-key
docker compose -f docker/compose.yaml up -d --wait
```

| サービス | ポート |
|---|---|
| MySQL 8.4 | `127.0.0.1:33084` |
| MariaDB 11.4 | `127.0.0.1:33114` |
| PostgreSQL 18 | `127.0.0.1:54318` |
| sshd | `127.0.0.1:2222` |

## 環境変数

| 変数 | 用途 |
|---|---|
| `JUIZ_DATA_DIR` | データの保存場所を変える（開発用） |
| `JUIZ_LANGUAGE` | UI の言語。`ja` で始まれば日本語、それ以外は英語。未設定ならシステムの言語 |
| `JUIZ_TRACE` | 設定すると起動時の各処理の経過時間を標準エラーに出す |
| `JUIZ_ITEST` | 設定すると結合テストを実行する |
| `JUIZ_TEST_DB_PASSWORD_FILE` | テスト用パスワードファイルの場所（既定は `docker/secrets/test-db-password`） |

## 構成

| パス | 内容 |
|---|---|
| `apps/juiz` | GPUI アプリ本体 |
| `crates/juiz-core` | 結果・接続設定・スキーマなどの共通モデル、DB ごとの SQL 表記、編集・構造変更の SQL 生成 |
| `crates/juiz-db` | MySQL / MariaDB / PostgreSQL への接続とカタログの読み取り |
| `crates/juiz-session` | 接続セッション、ダンプ / リストア |
| `crates/juiz-sql` | SQL の文分割、読み書きの判定、整形、補完 |
| `crates/juiz-store` | 接続設定・パスワード・履歴・クエリタブの保存 |
| `crates/juiz-tunnel` | SSH / AWS SSM トンネル |
| `docker` | 結合テスト用の Docker 環境 |
| `packaging/macos` | Info.plist とアイコン |

## ライセンス

[MIT License](LICENSE)

## サードパーティのライセンス

- アイコン: [Lucide](https://lucide.dev/)（ISC License, `apps/juiz/assets/icons/LICENSE-LUCIDE`）
- フォント: IBM Plex（SIL Open Font License 1.1, `apps/juiz/assets/fonts/LICENSE-IBM-Plex.txt`）
