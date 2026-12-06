# Linux へのインストール

Nayuta は Linux では **fcitx5** と **IBus** の両方のフロントエンドを同梱して頒布しています。辞書・
ニューラルモデル・ONNX Runtime をすべてパッケージに含むため、オフラインでもインストール直後から動作します。

対応環境（1つのバイナリで以下すべてをカバーします）:

| ディストリビューション | バージョン |
| --- | --- |
| Ubuntu | 24.04 / 24.10 / 25.04 以降 |
| Debian | 13 (trixie) 以降 |
| その他 | glibc 2.39+, fcitx5 5.1.x, GTK3 + WebKitGTK 4.1 が利用可能な x86_64 Linux |

> **Ubuntu 22.04 / Debian 12 は非対応です。** fcitx5 が 5.0 系で、アドオンの ABI
> (`libFcitx5Core.so.5`) が 5.1 系と互換でないためです。IBus フロントエンドは fcitx5 に依存しませんが、
> 同一パッケージに含まれる fcitx5 アドオンの依存関係を満たせないため、インストールできません。

## インストール方法

3 通り用意しています。用途に応じて選んでください。

### 1. ワンライナー（推奨 / sudo 不要）

`~/.local` 配下にインストールします。システムのファイルは一切変更しません。

```bash
curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta-desktop/main/packaging/linux/install.sh | bash
```

システム全体（`/usr/local`）に入れたい場合は `--system` を付けます（`sudo` を使います）:

```bash
curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta-desktop/main/packaging/linux/install.sh | bash -s -- --system
```

特定のバージョンを入れたい場合:

```bash
curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta-desktop/main/packaging/linux/install.sh | bash -s -- --version v0.1.0
```

インストーラの主なオプション:

| オプション | 意味 |
| --- | --- |
| `--system` | `/usr/local` にインストール（要 sudo） |
| `--prefix DIR` | 任意のプレフィックスにインストール |
| `--version TAG` | リリースタグを指定（既定: latest） |
| `--no-fcitx5` / `--no-ibus` | 使わないフロントエンドを省略 |
| `--force` | 既存のインストールを上書き |

アンインストールは、インストール時に配置される `~/.local/share/nayuta/uninstall.sh` を実行します。

```bash
~/.local/share/nayuta/uninstall.sh            # プログラムのみ削除
~/.local/share/nayuta/uninstall.sh --purge    # 学習データ・設定も削除
```

### 2. tar.gz から手動で

リリースはすべて prerelease なので `releases/latest` は 404 を返します。atom フィードからタグを解決して
から取得してください（`install.sh` も同じ方法を使っています）。

```bash
tag=$(curl -fsSL https://github.com/mineral232323/nayuta-desktop/releases.atom |
      grep -m1 -oE 'releases/tag/[^"<]+' | sed 's|releases/tag/||')
curl -fLO "https://github.com/mineral232323/nayuta-desktop/releases/download/$tag/nayuta-linux-x64.tar.gz"
tar -xzf nayuta-linux-x64.tar.gz
cd nayuta-linux-x64
./install.sh                      # ~/.local へ
./install.sh --prefix "$HOME/opt/nayuta"   # 任意の場所へ
```

### 3. .deb（Debian / Ubuntu）

```bash
tag=$(curl -fsSL https://github.com/mineral232323/nayuta-desktop/releases.atom |
      grep -m1 -oE 'releases/tag/[^"<]+' | sed 's|releases/tag/||')
ver=${tag#v}
curl -fLO "https://github.com/mineral232323/nayuta-desktop/releases/download/$tag/nayuta_${ver}_amd64.deb"
sudo apt install "./nayuta_${ver}_amd64.deb"
```

`apt` を使うと依存パッケージ（`libfcitx5core7` など）が自動で入ります。`dpkg -i` だけでは依存関係が
解決されないため、`sudo apt -f install` を併用してください。

削除は `sudo apt remove nayuta`（`--purge` でシステム側の設定も削除）。ユーザーの学習データは
`~/.local/share/nayuta` に残るので、消す場合は手動で削除してください。

## インストール後の設定

デーモン (`nayuta-daemon`) は最初の入力時にフロントエンドが自動起動します。手動での起動は不要です。

### fcitx5

```bash
fcitx5-remote -r        # fcitx5 を再起動（設定を読み直させる）
fcitx5-configtool       # 「入力メソッド」→ 追加 → Nayuta
```

`fcitx5-remote -r` の代わりにログアウト → ログインでも構いません。入力メソッドの一覧に Nayuta が
現れない場合は、fcitx5 がアドオンを認識できていません。`fcitx5-diagnose` の "Addons" セクションを
確認してください。

### IBus

```bash
ibus-daemon -drx
ibus-setup              # 「インプットメソッド」→ 追加 → 日本語 → Nayuta
```

`ibus list-engine | grep -i nayuta` でエンジンが登録されているか確認できます。

### 設定アプリ

```bash
nayuta-settings
```

ユーザー辞書の管理、学習のリセット、変換設定の変更ができます。アプリケーションメニューにも
「Nayuta 設定」として登録されます。

## インストール先のレイアウト

`--prefix`（既定 `~/.local`）配下、`.deb` の場合は `/usr` 配下に以下を配置します。

```
bin/nayuta-daemon            変換エンジンの常駐プロセス
bin/nayuta-cli               辞書管理・変換の確認用 CLI
bin/ibus-engine-nayuta       IBus エンジン
bin/nayuta-settings          設定アプリ (Tauri)
lib/nayuta/libonnxruntime.so ONNX Runtime 1.31.1
lib/fcitx5/nayuta.so         fcitx5 アドオン
share/nayuta/assets/         辞書 (dict/) とモデル (model/)
share/fcitx5/addon/nayuta.conf
share/fcitx5/inputmethod/nayuta.conf
share/ibus/component/nayuta.xml
share/applications/nayuta-settings.desktop
```

`~/.local` のような非標準プレフィックスにインストールした場合、`install.sh` は fcitx5 のアドオン定義に
**絶対パス** (`Library=/home/<user>/.local/lib/fcitx5/nayuta`) を書き込みます。fcitx5 は自身の
コンパイル時アドオンディレクトリしか探さないため、この書き換えがないとアドオンが読み込まれません。
そのため環境変数 (`FCITX_ADDON_DIRS`) の設定は不要です。

## ユーザーデータ

| パス | 内容 |
| --- | --- |
| `~/.local/share/nayuta/` | ユーザー辞書 (`user_dict.tsv`)、オンライン学習 (`online_learner.json`) |
| `~/.config/nayuta/config.toml` | 設定ファイル |
| `$XDG_RUNTIME_DIR/nayuta/daemon.sock` | デーモンの UNIX ソケット |

## トラブルシューティング

**入力メソッド一覧に Nayuta が出ない**
`fcitx5-remote -r` で fcitx5 を再起動してください。古い手動インストール
(`/usr/lib/fcitx5/nayuta.so`, `/usr/share/fcitx5/addon/nayuta.conf`) が残っていると衝突します。
`install.sh` はこれらを検出して警告を出します。

**変換が遅い / 最初の入力で数秒待たされる**
初回起動時に辞書の mmap とモデルのロードが走ります（数秒）。2 回目以降はデーモンが常駐するため
即座に変換されます。

**`scorer: false` と表示される**
ONNX Runtime が見つかっていません。`nayuta-cli daemon-status` で確認し、`lib/nayuta/libonnxruntime.so`
が存在するか、`NAYUTA_ASSETS_DIR` が辞書を指しているかを確認してください。

**fcitx5 のバージョンが古い**
`fcitx5 --version` が 5.1 未満だとアドオンをロードできません（`.deb` なら `apt` が弾きます）。

**ログを見たい**
`RUST_LOG=nayuta_engine=debug nayuta-daemon --socket ...` のように環境変数で出力を制御できます。
fcitx5 側のログは `fcitx5 -d --verbose '*=5'` で確認できます。

## ビルド（配布物を作る場合）

```bash
bash scripts/setup_assets.sh                      # 辞書・モデルを assets/ にリンク
NAYUTA_ORT_LIB=/usr/lib/nayuta/libonnxruntime.so \
  bash packaging/linux/build-bundle.sh            # dist/nayuta-linux-x64/
bash packaging/linux/build-deb.sh                 # dist/nayuta_<version>_amd64.deb
```

詳細は [`packaging/linux/`](../packaging/linux/) の各スクリプトを参照してください。CI は
`.github/workflows/linux.yml` が `v*` タグで tar.gz と .deb を GitHub Releases に添付します。
