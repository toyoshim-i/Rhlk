# Rhlk
[![CI](https://github.com/toyoshim-i/Rhlk/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/toyoshim-i/Rhlk/actions/workflows/ci.yml)
[![Compat Manual Status](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Ftoyoshim-i%2Faction-stores%2Fmain%2Fbadges%2Frhlk%2Fcompat-manual.json)](https://github.com/toyoshim-i/Rhlk/actions/workflows/ci.yml?query=event%3Aworkflow_dispatch)
[![Last Commit (main)](https://img.shields.io/github/last-commit/toyoshim-i/Rhlk/main?logo=github)](https://github.com/toyoshim-i/Rhlk/commits/main)

X68000 向けリンカ **HLK/HLKX** を、Rust でホスト OS ネイティブ動作させるために移植したプロジェクトです。  
Rust 実装本体はリポジトリトップ直下（`src/`, `Cargo.toml`）にあります。

## このリポジトリについて
- オリジナル実装: HLK / HLKX（68000 アセンブリ実装）
- 本実装: Rust による移植版（`rhlk`）
- 目的: 既存 HLKX 互換動作を、開発しやすい形で再現すること

## 免責・注意事項
- 本プロジェクトは **AI を用いた実験的移植** です。
- Rust 実装コードは **人手で直接コーディングせず、AI 生成のみ** で構築しています。
- **無保証** です。利用によって生じたいかなる損害についても責任を負いません。
- 実運用では必ず、対象ワークロードで追加検証してください。

## 特徴と使い方

### シェル補完スクリプトの自動生成
`cargo build` または `cargo run` を実行すると、プロジェクトルートの `completions/` ディレクトリ配下に自動的に各シェル（bash, zsh, fish, elvish）向けの補完スクリプトが生成されます。

### エラー表示と互換モード
- **モダンエラー表示（デフォルト）**: リンクエラーや式解析の不正などを分かりやすい英語メッセージで表示します。
- **互換モード (`--compat`)**: オリジナル HLK/HLKX と同じ日本語エラーメッセージを出力し、Shift_JIS との完全一致検証を容易にします。

### 完全スタティックリリースビルド
GitHub Releases にて公開される Linux 用バイナリは `musl` ターゲットで完全スタティックリンクされており、Glibc のバージョンを問わず動作します。

## 検証状況（概要）
以下の検証を継続実施しています。

- Rust unit/integration tests / オリジナル HLKX との回帰比較
  - `cargo test`（従来の bash スクリプト `run_hlkx_regression.sh` から Rust ネイティブな統合テストに移行し、標準出力・エラーメッセージ・生成バイナリの完全一致を検証しています）
- 最終生成物比較
  - HAS + 原版 HLK + Rhlk の end-to-end 比較を実施

詳細な手順・結果は以下を参照してください。
- [docs/porting/2026-02-27-test-guide.md]
- [docs/porting/2026-02-27-regression-harness.md]
- [docs/porting/2026-02-27-final-executable-compare.md]

## ライセンスについて
- HLK は **そると氏** の著作物です。
- HLKX 改造部分は **TcbnErik 氏** の著作物です。
- 本リポジトリの Rust 移植部分は別実装ですが、オリジナル由来部分の権利関係を変更するものではありません。
- オリジナル配布条件・ライセンスの詳細は必ず [external/hlkx/README.md] を参照してください。

## 関連
- HLKX: `external/hlkx`
- run68x: `external/run68x`
- u8tosj: `external/u8tosj`

[docs/porting/2026-02-27-test-guide.md]: docs/porting/2026-02-27-test-guide.md
[docs/porting/2026-02-27-regression-harness.md]: docs/porting/2026-02-27-regression-harness.md
[docs/porting/2026-02-27-final-executable-compare.md]: docs/porting/2026-02-27-final-executable-compare.md
[external/hlkx/README.md]: external/hlkx/README.md
