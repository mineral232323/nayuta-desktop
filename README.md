> **このリポジトリはアーカイブされました。開発は [mineral232323/nayuta](https://github.com/mineral232323/nayuta) に統合されています。**
>
> Android IME と Desktop IME（Linux / Windows）は同じモノレポで管理され、リリースも統合タグ（`v*`）で
> 全プラットフォームの成果物が同じリリースに並びます。今後の更新は新リポジトリで行われます。
>
> - インストール: [docs/desktop/INSTALL_LINUX.md](https://github.com/mineral232323/nayuta/blob/master/docs/desktop/INSTALL_LINUX.md)
> - ビルド: [docs/desktop/README.md](https://github.com/mineral232323/nayuta/blob/master/docs/desktop/README.md)
> - 最新リリース: https://github.com/mineral232323/nayuta/releases
>
> 既存の 0.1.x をお使いの場合、設定アプリの「更新」からこのリポジトリの最終リリース
> （新しいリポジトリを参照するビルド）へ更新でき、以後は自動で新リポジトリを参照します。

# nayuta-desktop

Android IME **[Nayuta](https://github.com/mineral232323/nayuta)** の変換エンジンをデスクトップ向け（Linux `fcitx5` / `ibus`、Windows Beta、macOS Beta）に移植するマルチプラットフォーム IME モノレポです。

## インストール

### Linux

対応: Ubuntu 24.04+ / Debian 13+（x86_64）。fcitx5 5.1 系と IBus の両方を同梱し、辞書・モデル・
ONNX Runtime を含むためオフラインでも動作します。

```bash
# sudo 不要。~/.local にインストール
curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta/main/packaging/linux/install.sh | bash

# システム全体 (/usr/local) に入れる場合
curl -fsSL https://raw.githubusercontent.com/mineral232323/nayuta/main/packaging/linux/install.sh | bash -s -- --system
```

`.deb` を使う場合:

```bash
# リリースは prerelease のみなので `releases/latest` は 404。atom フィードからタグを解決する
tag=$(curl -fsSL https://github.com/mineral232323/nayuta/releases.atom |
      grep -m1 -oE 'releases/tag/[^"<]+' | sed 's|releases/tag/||')
ver=${tag#v}
curl -fLO "https://github.com/mineral232323/nayuta/releases/download/$tag/nayuta_${ver}_amd64.deb"
sudo apt install "./nayuta_${ver}_amd64.deb"
```

インストール後は fcitx5 を再起動 (`fcitx5 -dr`) し、`fcitx5-configtool` で「Nayuta」を追加して
ください（IBus の場合は `ibus-daemon -drx` 後に `ibus-setup`）。詳細・トラブルシューティングは
[Linux インストールガイド](docs/INSTALL_LINUX.md) を参照してください。

### Windows (Beta)

[GitHub Releases](https://github.com/mineral232323/nayuta/releases) から `NayutaSetup-x64.exe`
（インストーラ）または `nayuta-windows-x64.zip` をダウンロードしてください。`nayuta_tsf.dll` は TSF
テキストサービスとして動作し、`nayuta-daemon.exe` に名前付きパイプ経由で接続します。

## アーキテクチャ

- **コア & 常駐デーモン (`nayuta-engine` / `nayuta-session` / `nayuta-daemon`)**: Rust 製。`.ndict` mmap 辞書 + Bigram 誘導ビーム + ONNX 2段 BERT リランカー + オンライン学習 + ローマ字/文節状態機械を集約。
- **共有 IPC クライアント (`nayuta-client` / `nayuta-client-ffi`)**: UDS / Named Pipe 通信とデーモン自動起動を Rust に集約し、C++ / Swift フロントエンドへ C ABI 静的ライブラリとして提供。
- **フロントエンド (`frontends/`)**:
  - `fcitx5` (Linux, C++20 / CMake)
  - `ibus` (Linux, Pure Rust / D-Bus)
  - `windows` (Beta, C++ TSF COM DLL)
  - `macos` (Beta / Low priority, Swift IMKit)
- **設定アプリ (`apps/nayuta-settings`)**: Tauri v2 製。ユーザー辞書管理・学習リセット・変換設定。

## ドキュメント

- [アーキテクチャ設計](docs/ARCHITECTURE.md)
- [変換エンジン移植仕様 (v0.2.23 準拠)](docs/ENGINE_SPEC.md)
- [IPC プロトコル・セッション・C ABI 仕様](docs/PROTOCOL.md)
- [Linux インストールガイド](docs/INSTALL_LINUX.md)
- [Windows フロントエンド](frontends/windows/README.md)

## ビルド

```bash
cargo build --release                          # コア / デーモン / CLI / IBus
bash scripts/setup_assets.sh                   # 辞書・モデルを assets/ にリンク
bash packaging/linux/build-bundle.sh           # Linux 配布物 (tar.gz の中身)
bash packaging/linux/build-deb.sh              # .deb
```

`packaging/linux/build-bundle.sh` は fcitx5 アドオンも CMake でビルドするため、`cmake`・`pkg-config`・
`libfcitx5core-dev`（Debian/Ubuntu 名）が必要です。ONNX Runtime は `NAYUTA_ORT_LIB` で場所を指定します
（未指定時は `/usr/lib/nayuta/libonnxruntime.so` を探します）。
