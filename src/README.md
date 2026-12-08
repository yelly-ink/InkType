# Typist

Typist 在任何 Mac 应用里修正你刚打的字，也可以用灰色提示接下来的几个词。

**设计文档：[`docs/design.zh.md`](docs/design.zh.md)** 是主设计文档，也是行为、设置、架构和隐私规则的唯一权威来源。

- **Backward**（默认开）：打完一句粗糙的话后输入两个空格（整段输入三个），修正后的版本会显示在句子下方的框里：按 Tab 替换（替换后保留一个空格），按 Esc 保留原文。如果 macOS 的“连按两下空格键插入句号”开着，TextEdit、Notes 和 Mail 会在 Typist 读到之前把两个空格变成 ". "，所以在这些应用里 `;;` / `;;;` 也有效（设置页用一行字说明这一点；Typist 只读取这个 macOS 设置）。触发符也可以设为只用 `;;` / `;;;`。Write in 设为某种语言时，先按你输入的语言修正，再由 Apple 的 Translation 在本机翻译，只用已安装的语言：Typist 从不下载语言，缺少语言时会在预览里说明。
- **Forward**（默认关）：打字稍停后，接下来的几个词会以灰色显示在光标处：按 Tab（或 ⌘→）加上下一个词，快速连按两下 Tab 全部加上，按 Esc 关掉。

Typist 住在菜单栏里（Typing Suggestions，即 Forward；Turn Off in <app> 或 on <site>，针对你最后打字的地方；Settings…；Quit）。它在所有应用和网站里都工作，只有设置页“Off in these apps and sites”列表（`typing.off`）里的除外。修正和提示来自 Apple 的本地模型或这台 Mac 上的 Ollama。Chat API（自己填的 OpenAI 兼容接口）是需要主动选择的选项，默认关闭，选了它打的字才会离开这台 Mac。

Bundle id 是 `ink.yelly.typist`，数据在 `~/Library/Application Support/Typist`，有自己单独的辅助功能权限。

## 目录结构

见 `docs/design.zh.md` 第 3 节。简单说：`src-tauri/crates/typist-core`（设置、选区、模型客户端、存储），`src-tauri/crates/typist-engine`（打字功能本身），`src-tauri/src`（应用外壳），`ui/`（设置页），`tests/`（Node 测试，以及 Rust 测试共用的 fixtures）。

## 构建与测试

需要 Rust、Node 20+、Xcode 的 Swift 工具链（用于 `apple/typist-helper.swift`），以及 `cargo install tauri-cli`。

```sh
cd src-tauri
cargo test                      # Rust: typist-core 87, typist-engine 55, the app 3 (10 ignored)
cd .. && npm test               # Node: 10
scripts/dev-app.sh              # Typist Dev, signed: src-tauri/target/debug/bundle/macos/Typist Dev.app
scripts/dev-app.sh --release    # Typist, signed: src-tauri/target/release/bundle/macos/Typist.app
```

`cargo test -p typist-core` 或 `-p typist-engine` 只跑一个 crate。改了 `settings.rs` 里的注册表后，用 `TYPIST_UPDATE_GOLDEN=1 cargo test -p typist-core schema_fixture_is_current` 刷新 `tests/fixtures/settings-schema.json`。

Debug 构建读取 `TYPIST_DATA_DIR`（一个文件夹）代替真实数据文件夹，用于真机测试。

### 构建后保留辅助功能权限

macOS 把辅助功能权限绑定在应用的签名上。临时签名（`--no-sign`、`codesign -s -`）每次构建都会变，所以以前每次重新构建都会丢掉权限。`scripts/dev-app.sh` 构建 Typist Dev（`ink.yelly.typist.dev`，数据在 `TypistDev`），加 `--release` 时构建 Typist（`ink.yelly.typist`，数据在 `Typist`），并用 `scripts/signing.local` 里指定的本地自签名开发证书签名，这样重新构建后辅助功能权限仍然有效。权限匹配的是“这个 bundle id，由这张证书签名”，之后的每次构建都满足这一条，所以每个 bundle id 只需要主人授权一次。

- `scripts/signing.local` 不纳入版本控制（已加入 gitignore）；复制 `scripts/signing.local.example`，填入签名身份、它所在的钥匙串和构建锁路径。脚本只读取这些值，从不修改那个钥匙串或证书。
- 签名钥匙串只在 `codesign` 运行期间留在用户搜索列表里。一个 trap 会把列表恢复成只有 `login.keychain-db`，并锁上该钥匙串，构建失败时也一样：曾经有一个锁着的自定义钥匙串留在列表里，导致登录时 WindowServer 卡死。
- 同一时间只做一次签名构建：脚本会拿一把共享锁，这样两次构建不会互相把对方的钥匙串从列表里拿掉。
- 除了签名步骤之外，不要对签名钥匙串运行 `show-keychain-info`、`dump-keychain` 或 `find-identity`：钥匙串锁着时，它们会在屏幕上弹出解锁对话框。
- 用 `codesign -dvv "…/Typist.app"` 检查构建：`Authority=` 应该是那张开发证书。

`;;` 改写在 Apple 模型上的基准测试（19 句粗糙句子加 6 句留出句，旧提示词对比新提示词）：
`TYPIST_TEST_HELPER=$PWD/binaries/typist-helper-aarch64-apple-darwin TYPIST_REFINE_BENCH=after cargo test -p typist-engine
refine_bench -- --ignored --nocapture`（旧提示词用 `before`），需要先构建一次以生成助手。

给其他人用的构建需要正式的签名配置；这张证书只用于这台 Mac 上的副本。
