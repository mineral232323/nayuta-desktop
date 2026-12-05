# nayuta-desktop

Android IME **[Nayuta](https://github.com/mineral232323/nayuta)** の変換エンジンをデスクトップ向け（Linux `fcitx5` / `ibus`、Windows Beta、macOS Beta）に移植するマルチプラットフォーム IME モノレポです。

## アーキテクチャ

- **コア & 常駐デーモン (`nayuta-engine` / `nayuta-session` / `nayuta-daemon`)**: Rust 製。`.ndict` mmap 辞書 + Bigram 誘導ビーム + ONNX 2段 BERT リランカー + オンライン学習 + ローマ字/文節状態機械を集約。
- **共有 IPC クライアント (`nayuta-client` / `nayuta-client-ffi`)**: UDS / Named Pipe 通信とデーモン自動起動を Rust に集約し、C++ / Swift フロントエンドへ C ABI 静的ライブラリとして提供。
- **フロントエンド (`frontends/`)**:
  - `fcitx5` (Linux, C++20 / CMake)
  - `ibus` (Linux, Pure Rust / D-Bus)
  - `windows` (Beta, C++ TSF COM DLL)
  - `macos` (Beta / Low priority, Swift IMKit)

## ドキュメント

- [アーキテクチャ設計](docs/ARCHITECTURE.md)
- [変換エンジン移植仕様 (v0.2.17 準拠)](docs/ENGINE_SPEC.md)
- [IPC プロトコル・セッション・C ABI 仕様](docs/PROTOCOL.md)
