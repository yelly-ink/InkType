# Typist 设计文档

本文是 Typist 的主设计文档，也是唯一的权威来源。`README.md` 和 `AGENTS.md` 都指向这里；它们和本文不一致时，以本文为准。任何改变设计的提交（行为、按键、设置项、菜单、隐私规则、架构、构建流程）都要在同一个提交里更新本文。

本文按 `main` 上的代码描述（写于 a316306 之后）。代码标识符、设置键、路径和命令保留英文。看不清楚或没有在真机上验证的地方标为“待确认”，并汇总在第 8 节。

## 1. Typist 是做什么的

Typist 是一个 macOS 菜单栏应用，在任何 Mac 应用的文本框里帮人打字：

- **Backward（向后，默认开）**：修正刚打完的句子或段落。打完一句粗糙的话后输入触发符，Typist 在句子下方显示修正后的版本，按 Tab 替换，按 Esc 保留原文。可以顺带翻译成指定语言。
- **Forward（向前，默认关）**：打字停顿后，在光标处用灰色显示接下来的几个词，按 Tab 接受。

设计目标是少移动鼠标、少点击、少按键、少占屏幕（见 `AGENTS.md` 的 UI 规则）。默认情况下文字只在本机处理：用 Apple 的本地模型或本机的 Ollama。只有用户自己选了 Chat API（自己填的 OpenAI 兼容接口），文字才会离开这台 Mac。Typist 不联系、也不依赖任何公司内部服务。

## 2. 用户看到的行为

### 2.1 Backward：修正刚打的字

**触发符**（设置项 `typing.trigger`）：

| 取值 | 句子 | 段落 |
|---|---|---|
| `spaces`（默认） | 句子后连打两个空格 | 三个空格 |
| `marks` | 紧跟在文字后输入 `;;` | `;;;` |

- 选 `spaces` 时，如果 macOS 的“连按两下空格键插入句号”（`NSAutomaticPeriodSubstitutionEnabled`）开着，`;;` / `;;;` 也同时有效。原因是 Cocoa 文本框会在 Typist 读到之前把两个空格变成 ". "，而 ". " 和普通句尾分不出来。Typist 只读取这个系统设置，从不修改它；系统里没有这个键时按 macOS 默认值（开）处理。
- Chrome 的 contenteditable 会把连续空格存成不换行空格，`U+00A0` 也算空格。
- `;;;;` 及更多分号不算触发。`;;` 前面是空白不算触发。`;;` 前面是 `; ) } ( { [` 时视为代码，不改写。
- 只打了一个 `;` 时不出 Forward 建议，并在 0.12 秒（`MARK_PAUSE_S`）后再看一次，这样隔一下再打第二个 `;` 也能接上。

**哪些文字会被改写**：触发符前面的当前句子（或段落）。超过 2000 字符（`SPAN_MAX`）不改写，被判为代码不改写，像密钥或密码也不改写。终端、代码编辑器和 IDE（`trigger::NO_REWRITE_APPS`，包括 VS Code、Xcode、JetBrains 系列等）里不改写。光标前 400 字符的代码分数 ≥ 0.6（比如浏览器里的代码块）也不改写。

**发给模型的内容**：要改写的句子，加上这一句所在行的前后文字（最多前 1500、后 500 字符，`engine::BEFORE_CHARS` / `AFTER_CHARS`）。前后文字如果像密钥就不带。只带本行，是因为带上更早的行时，Apple 的模型会把它们复述出来或全部重写（rewrite-1 的第二轮真机测试）。

**提示词**：角色是“细心的文字编辑”，只改语法、拼写、标点和用词，必须保留原意：人物和谁做了什么、时态、事实、地点、数量、名字、数字、链接都不能变，不缩写、不总结、不回答。缩写（pls、u、tmrw）写全。带四个简短示例。Apple 的模型把这些规则作为会话指令提前预热，提示词里只放草稿和上下文。

**意思守卫**（`engine::faithful`）：改写结果出现以下情况就不采用：少了某类人物（我/我们/你/他/她/他们）、丢了否定、数字或链接，内容词保留不到 70%，长度不到原文 60%，超过原文 3 倍加 12 个词，凭空多出内容，或者把请求句改成了陈述句。中文按字比较。不通过时再用更严格的提示（“改得越少越好”）问一次；还不通过就什么都不显示，设置页状态行显示 `rwlost` 的说明，原文不动。

**翻译**（设置项 `typing.writeIn`，默认 `same`）：先在原语言里修正并通过意思守卫，然后才用 Apple 的 Translation 翻译成目标语言。只用已安装的语言包，Typist 从不下载语言包或模型。文字已经是目标语言时直接显示修正结果。语言包缺失或翻译失败时显示未翻译的修正结果，预览框的按键行前面加一句原因，例如 "Not translated: Japanese isn't downloaded"。目标语言有 13 种：en、zh-Hans、zh-Hant、ja、ko、es、fr、de、it、pt、ru、hi、vi。翻译需要 macOS 26。

**预览框**：出现在这一行下方，内容是修正结果，下面一行是按键说明 "Tab replaces · Esc keeps yours"。
- Tab：用修正结果替换原句和触发符。用空格触发时在后面补一个空格，`;;` 触发时不补。
- Esc：写回用户原文，只去掉触发符（两三个空格变成一个空格）。用写回而不是删除，是因为 Chrome 会忽略空的辅助功能写入，而有内容的写入可以退回到粘贴。
- 修正结果和原文完全一样时不显示（`rwsame`）。
- 模型回答期间用户继续打字、切换了应用，结果就作废。
- 刚按过 Esc 的 5 秒安静期不影响 `;;`：故意输入的触发符是一次请求（`route()` 先看触发符，再看 Esc 暂停）。

### 2.2 Forward：灰色续写

- 默认关。打字停顿 `typing.pauseMs`（默认 550 ms，可设 150 到 2000）后，读一次当前文本框，在光标处显示灰色的后续文字。
- 只在一行的末尾出现：光标后本行还有文字（`midline`）或光标在单词中间（`midword`）时不出。光标前至少要有 3 个词（两个汉字算一个词）。
- 只把光标前的文字发给模型，最多 1000 字符（`PREFIX_CHARS`），Apple 的模型只取最后 400 字符。光标后的文字只用来检查，不发送。发送前先做密钥检查。
- 长度：至少 2 个词，在第一个自然断点结束（句末，或 `, ; :`），最多 12 个词或一句话。只有一个词时，必须是句末才显示。没有断点时往回裁掉 "the"、"to" 这类不能结尾的词。
- 不显示的情况：只有标点、模型在猜（Ollama 平均 token 对数概率低于 -2.2）、重复已有内容、和光标后下一行重复。宁可不显示也不显示差的建议。
- 继续打出和灰字相同的字时，灰字跟着缩短，不再问模型。用户打了别的字、点击、滚动或切换应用时灰字消失。没人理会的灰字 20 秒后消失。
- 缓存：每个应用最近 16 个回答只保存在内存里（`ANSWERS_MAX`）。退格回到问过的位置时直接显示，没有值得显示的前缀不再问。
- 限流：每分钟最多 40 次模型调用；某次调用超过 1.5 秒，就休息 10 秒（状态 `budget`）。
- Ollama 的模型在最后一次建议后保持加载 2 分钟（`keep_alive`），Typist 关闭建议时请 Ollama 卸载它加载过的模型。Typist 没调用过 Ollama 时从不联系它。

### 2.3 按键

Tab、⌘→、Esc 只在灰字或预览框显示时才从系统拿走，隐藏后立刻还给当前应用。其他时候这些键照常到达用户的应用。

| 按键 | 灰字 | 预览框 |
|---|---|---|
| Tab | 接受下一个词 | 替换整句 |
| 0.3 秒内连按两次 Tab | 接受剩下的全部 | — |
| ⌘→ | 接受下一个词 | — |
| Esc | 关闭灰字，这个应用安静 5 秒 | 关闭，保留原文 |

- 防误触：一次 Tab 接受后 0.3 秒内，如果再来一个 Tab 但已经没有灰字，这个 Tab 会被拦下，不会变成制表符。
- 有灰字以外的 Tab 被拿走但没东西可接受时，Typist 把 Tab 原样发回给当前应用（`pass_tab`）。
- 接受的文字通过辅助功能写入；写入无效时退回到剪贴板粘贴，并恢复剪贴板。
- 编译时设置 `TYPIST_TAB_HOLD` 时，模型调用进行中按下的 Tab 会被暂扣 0.25 秒：期间来了灰字就接受，否则发回应用。默认构建不开。

### 2.4 菜单栏

Typist 是 accessory 应用，没有 Dock 图标，只在菜单栏显示图标 B（Tab 箭头指向竖线）。菜单栏图标是模板图，跟随菜单栏颜色。缺少辅助功能权限时，图标变成灰色字形加橙色圆点，提示文字为 "Typist needs Accessibility"。

菜单从上到下：

1. **Turn On Accessibility…**（及其下方分隔线）：只在缺少权限时出现。点击弹出 macOS 的授权提示，并打开“隐私与安全性 > 辅助功能”。不修改任何权限。
2. **Typing Suggestions**（勾选项）：勾选状态等于 `typing.enabled && typing.forward`。点击切换 Forward；打开时同时把 `typing.enabled` 设为 true。取消勾选只关 Forward，Backward 不受影响。
3. **Turn Off in 〈应用〉 / Turn Off on 〈网站〉**：只在 Typist 运行并知道用户上次在哪里打字时出现。点击把这个应用或网站加入 `typing.off`；已在列表里时显示为 **Use Again in/on …**，点击移出列表。被禁止的应用（2.7 节）和无痕窗口不出现这一项；浏览器在读到网站之前也不出现，避免误关整个浏览器。网站通过覆盖它的那一项恢复，可能是上级域名。
4. **Settings…**（⌘,）
5. **Quit Typist**（⌘Q）

菜单每 2 秒刷新一次辅助功能状态和开关状态，图标只在变化时重画，不闪烁。

### 2.5 设置页

一页，改动即保存，每 2 秒刷新状态行（不重画输入框，正在输入的框保持焦点）。布局是 A 方案（Backward 在前）：

1. **Backward 组**
   - `typing.backward` 开关 "Backward: fix what you typed"，下方说明随触发符变化，并显示当前状态行（为什么在等、为什么没出结果，见 `ui/typist-logic.mjs` 的 `TYPING_WHY`）。
   - `typing.trigger`：Two spaces / three spaces，或 `;;` / `;;;`。
   - `typing.writeIn`：Same language as I type，或 13 种语言之一。语言包缺失或不支持时下面多一行说明。
   - 系统“连按两下空格插入句号”开着且触发符是空格时，组末显示一行提醒，说明 Typist 在 TextEdit、Notes、Mail 里会改用 `;;`，以及在哪里关掉这个系统设置。
2. **Forward 组**
   - `typing.forward` 开关 "Forward: next words in grey"，下方是本周统计（省下的按键数、建议采纳率、灰字出现的中位时间）。
   - `typing.with`（Suggest with）：Auto、Apple's on-device model、Ollama on this Mac、Chat API。下方一行说明当前由谁回答、怎么修好；选 Chat API 时说明打的字会离开这台 Mac。
   - `typing.ollamaModel`：默认 `qwen2.5:1.5b`。选 Chat API 时隐藏。说明里写明 Typist 从不下载模型。
   - Chat API 的三行，只在选了 Chat API 时显示：`typing.chatApiUrl`（Chat API endpoint，OpenAI 兼容的基础地址，只接受 https，或指向本机的 http）、`typing.chatApiModel`（Chat API model）、Chat API key（密码框，可不填；回车后存进登录钥匙串，清空后回车删除；框里从不显示已存的 key，下方一行只说有没有存）。三项默认都是空的。
   - `typing.pauseMs`：停顿多久后再问。
3. **Off in these apps and sites**（`typing.off`）：已关闭的应用和网站以标签显示，点 × 移除；输入框里填应用 bundle id 或网站后回车添加，粘贴的网址只保留主机名。`example.com` 也覆盖它的子域名。
4. **Accessibility**：显示开或关；关时显示 Open System Settings 按钮。
5. 页脚显示版本号。

规则：
- 设置注册表只有 `typing.*` 这一组键（`settings::SECTION = "typist"`）。其他键一律拒绝，整次保存要么全部成功要么全部不写。Chat API key 不是设置项，只在钥匙串里（`chat_api_key` 命令）。
- `typing.enabled` 是隐藏的总开关，没有对应的行。在设置页打开 Backward 或 Forward 时会同时把它设为 true，否则只有菜单栏的 Typing Suggestions 能重新打开它。
- 没有 Lab。将来的实验功能要有自己默认关闭的开关，并先由负责人决定。
- 开关目前画成复选框样式（`.toggle`），不是设计稿里的拨动开关样式。

### 2.6 启动与辅助功能权限

- 单实例：再次启动 Typist 只会打开设置页。
- 首次启动，或关着时权限丢了，启动后自动打开设置页，显示辅助功能那一行和按钮。
- 关闭设置窗口后 Typist 继续留在菜单栏。
- 权限授予后不用重启，设置页和菜单在一次 2 秒轮询内更新。
- Typist 只需要辅助功能这一项权限，不用键盘钩子、不用 CGEventTap、不用输入监控。它通过 `CGEventSourceSecondsSinceLastEventType` 知道“有键按下了”（不知道是哪个键），停顿后通过辅助功能读一次文本框。

### 2.7 哪里永远不工作

不管 `typing.off` 怎么设，以下情况都不读、不建议、不改写：

- Secure Input 开启时，密码框里；
- 浏览器的无痕窗口；
- 终端（Terminal、iTerm2、Warp、Ghostty、kitty、Alacritty、Hyper）；
- 密码管理器（1Password、Bitwarden、LastPass、Dashlane、KeePassXC、Enpass、钥匙串访问、Passwords）和 Microsoft 远程桌面；
- Typist 自己（`ink.yelly.typist`）。

列表在 `completions::DENY`。除此之外，Typist 在所有应用和网站里工作（opt-out），只避开 `typing.off` 里的项。旧版的白名单 `typing.apps` 已从设置注册表移除：白名单无法换算成关闭列表，所以 `typing.off` 从空开始，旧文件里的 `typing.apps` 保留但不再读取。

## 3. 架构

### 3.1 一个应用

- 一个 bundle：`ink.yelly.typist`（开发版 `ink.yelly.typist.dev`，名为 Typist Dev）。
- 一个主程序 `typist`，加上 Apple 助手 `typist-helper`（作为 Tauri 的 `externalBin` 打进应用，一起签名）。
- 一项系统权限：辅助功能。
- 最低系统版本 macOS 13.0。Apple 本地模型和翻译需要 macOS 26。
- 基于 Tauri 2，设置页是纯 DOM 的 ES 模块，没有 React。

### 3.2 目录与 crate

```
ui/                    设置页：settings.html、settings.mjs、settings.css、typist-logic.mjs（纯逻辑和文案）、theme.css
tests/                 Node 测试；fixtures/ 放 Rust 测试也会读的表（core::fixture）
scripts/dev-app.sh     构建并签名开发版或正式版（见第 5 节）
src-tauri/
  apple/typist-helper.swift  Apple 本地模型（FoundationModels）和 Translation，由 build.rs 编译
  icons/                     图标 B：app-icon.svg、tray.svg 及生成的尺寸
  src/                       应用外壳，唯一依赖 Tauri 的代码
    main.rs
    shell.rs                 菜单栏、设置窗口、TypistHost（按键、灰字面板）
    commands.rs              设置页调用的命令，只开放 typist 这一组设置
    answer.rs                Backward 改写的模型路由
    ghost_panel.rs           用 AppKit 画灰字和预览框
  crates/
    typist-core/             设置、读取选区与文本框、本地模型和 Chat API 客户端、存储
    typist-engine/           Forward（completions.rs）、Backward 的触发和修正翻译（rewrite.rs）、灰字绘制参数（ghost.rs）、统计（typing_stats.rs）、基准（typing_bench.rs）
```

依赖方向只有一条：

```
typist（应用） -> typist-engine -> typist-core
```

- `typist-core` 和 `typist-engine` 不链接 Tauri。引擎需要应用提供的东西都通过 `completions::TypistHost` 拿到：`complete`（一次改写请求）、`ghost_show` / `ghost_hide`（灰字面板）、`take_key`（拿走或归还 Tab、⌘→、Esc）、`card_live`（Typist 没有卡片，恒为 false）。`shell.rs` 实现它。
- crate 内部的模块路径保留最初的布局（`typist_core::core::…`），所以 typist-engine 里的 `super::settings`、`crate::core::…` 都解析到 typist-core。

### 3.3 typist-core 里有什么

- `core::settings`：设置注册表、读写、校验、数据目录。注册表只有 Typist 自己的 `typing.*` 键；文件里别的旧键保留但不读。
- `core::typing_apps`：`typing.off` 的校验、匹配（网站覆盖子域名）、切换，以及菜单栏那一行的文字。
- `core::actions`：密钥检查（`has_secret`）、代码判断（`classify`、`code_score`）、去掉回答外层的代码块或引号（`strip_wrapping`）。
- `core::local`：Apple 助手（含常驻进程 `Resident`）和 Ollama 客户端。
- `core::chat_api`：Chat API 客户端，最小的 OpenAI 兼容 `POST <endpoint>/chat/completions`（非流式）。没有内置主机；请求通过 `/usr/bin/curl` 发出，请求体和 key 经 stdin 以 curl 配置文件传入，不出现在命令行参数里；`--proto =https,http --proto-redir =https` 防止重定向到别的协议。key 存在登录钥匙串（generic password，服务名 `ink.yelly.typist.chat-api`），经 `security -i` 的 stdin 写入，从不写进 settings.json。
- `core::grant`：辅助功能权限、菜单栏图标状态和橙色圆点。
- `selection`：通过辅助功能读取前台应用、文本框、光标位置、网址和无痕状态，以及写入和粘贴退路。
- `core::store`：带版本号的 JSON 文件读写、备份和恢复。
- 没有更新源、没有使用计数、没有公司内部服务的探测或客户端。

### 3.4 线程与进程

| 线程或进程 | 做什么 |
|---|---|
| 主线程（Tauri / AppKit） | 菜单栏、设置窗口、全局快捷键回调、灰字面板 |
| 轮询线程（`spawn_poll`） | 每 2 秒读取辅助功能状态，在主线程刷新菜单 |
| 引擎监视线程（`completions::spawn`） | 开着时每 25 ms、关着时每 1 秒看一次；每秒检查 settings.json 是否变化；判断停顿，读文本框，调用模型，显示灰字或预览框 |
| 接受线程 | 每次接受时新开一个线程写入文字，期间监视线程不碰文本框 |
| `typist-helper serve` 子进程 | 常驻的 Apple 助手，见 3.6 |
| Ollama | 本机 HTTP 服务，由用户自己安装和启动 |

注意：`SHOWING` 等锁不是可重入的。主线程的按键回调里不能在持有 `SHOWING` 守卫的同时调用会再次加锁的函数（003a175 修过一次由 `match lock(&SHOWING)` 引起的死锁，测试 `no_match_holds_the_showing_lock` 防止回归）。

### 3.5 一次“看文本框”的流程（`suggest`）

1. Secure Input 开着：停（`secure`）。
2. 前台是终端，或在 `DENY` 里：停（`denied`）。在 `typing.off` 里：停（`offhere`）。
3. 读一次文本框，宽度足够一次改写使用（光标前 `SPAN_MAX + BEFORE_CHARS`，光标后 500 字符）。
4. 无痕窗口、浏览器网站在 `typing.off` 里：停。记下“上次打字的位置”供菜单栏使用。
5. 找触发符（只在 Backward 开着时）。找到就走改写（`rewrite_here`）；只有一个 `;` 就等；在不允许改写的应用里显示 `rwcode`。
6. 没有触发符：Forward 关着就停（`fwdoff`）；Esc 暂停中就停（`paused`）；否则检查前缀、查缓存、选模型、限流、调用模型、过滤，最后显示灰字并拿走按键。

### 3.6 模型路由

**Forward**（`completions::choose`）：

| `typing.with` | 用谁 |
|---|---|
| 未保存过（默认 `auto`） | 只用 Apple 的本地模型（见第 8 节待确认） |
| 用户保存了 `auto` | Apple 的模型就绪就用它，否则用 Ollama |
| `apple` | Apple 的模型 |
| `ollama` | Ollama |
| `chatapi` | Chat API（用户自己的接口）；不检查也不启动任何本地模型 |
| 保存的值这一版不认识（例如旧版本提供过、现已移除的路由） | 当作保存了 `auto`：Apple 的模型，否则 Ollama；从不改走 Chat API。旧值留在磁盘上 |

背后的规则：默认值不算用户的选择。`completions::allowed` 根据 `typing.with` 和它是否被保存过（`settings::typing_pick`），算出允许的本地模型（Apple, Ollama）。在被允许之前，Typist 不启动 Apple 助手，也不联系 Ollama。

**Backward**（`answer.rs` 的 `routes`）：同样跟随 `typing.with`。选了 Chat API 时只问 Chat API；否则依次尝试允许的 Apple、Ollama，第一个给出非空回答的就用。Auto 和本地模型失败时永远不会改走 Chat API。

**Chat API 的错误**：`chatnourl`（没填接口地址）、`chatnomodel`（没填模型）、`chatoff`（连不上）、`timeout`、`failed`、`empty`，状态行给出对应说明。

**Apple 模型不可用的原因**：`macos`（需要 macOS 26）、`helper`（助手缺失）、`device`（这台 Mac 不支持 Apple Intelligence）、`disabled`（Apple Intelligence 没开）、`notready`（模型还在下载）、`unavailable`。设置页的 Suggest with 下方给出对应的修复方法。

### 3.7 Apple 助手（`typist-helper`）

- Swift 编写，用 FoundationModels（本地模型）、NaturalLanguage（识别源语言）和 Translation。不联网、不写文件。
- `build.rs` 在构建时用 `xcrun swiftc -O` 编译到 `src-tauri/binaries/typist-helper-<target>`。编译失败时放一个只会回答 "unavailable" 的脚本，应用照样能打包，设置页说明原因。
- 命令：`check`（是否可用）、单次模式（从 stdin 读 `{"instructions","prompt"}`，流式输出 NDJSON），以及常驻的 `serve` 模式。
- `serve` 模式按行接收请求：`check`、`prewarm`（预热会话）、`complete`、`cancel`、`translate`、`pack`（查询语言包状态：installed、supported 即未下载、unsupported）。
- 引擎在开始打字时预热会话（最多每 5 秒一次）：Forward 开着时预热续写会话，同时预热改写会话，所以一次 `;;` 只需付草稿本身的时间。改写使用贪心解码，同样的草稿每次得到同样的结果。
- 打字功能关闭或不再允许 Apple 时，常驻进程被停掉。

### 3.8 设置与数据文件

- 数据目录：`~/Library/Application Support/Typist`；开发版（`ink.yelly.typist.dev`）用 `TypistDev`，测试副本不会读、迁移或锁住正式版的文件。
- `settings.json`：设置。文件带版本号，未知键保留，旧键（如 `typing.apps` 和旧版本留下的非 `typing.*` 键）保留但不读。
- `typing-stats.json`：最近 7 天的计数，只有事件和数字，没有文字、应用、网站或字段信息。
- 调试构建可用 `TYPIST_DATA_DIR`（一个目录）代替真实数据目录，用于真机测试。正式构建忽略它。
- Typist 从不读写别的应用的数据目录。

Typist 的设置键：

| 键 | 默认值 | 取值 |
|---|---|---|
| `typing.enabled` | `true` | 隐藏的总开关 |
| `typing.backward` | `true` | 布尔 |
| `typing.trigger` | `spaces` | `spaces` / `marks` |
| `typing.writeIn` | `same` | `same` 或 13 种语言 |
| `typing.forward` | `false` | 布尔 |
| `typing.with` | `auto` | `auto` / `apple` / `ollama` / `chatapi` |
| `typing.chatApiUrl` | 空 | https 地址，或指向本机的 http；不进导出 |
| `typing.chatApiModel` | 空 | 模型名；不进导出 |
| `typing.ollamaModel` | `qwen2.5:1.5b` | 模型名 |
| `typing.pauseMs` | `550` | 150 到 2000 |
| `typing.off` | 空 | 逗号分隔的 bundle id 和主机名，最多 100 项、4000 字符 |

## 4. 隐私与安全规则

- **默认不离开本机**：Auto、Apple、Ollama 都在本机运行，Ollama 只连 127.0.0.1:11434。只有用户自己选了 Chat API 并填了接口地址和模型，光标前的文字（Forward）或要改写的句子及其所在行（Backward）才会发到那个接口。没有内置的接口地址。
- **不联系公司内部服务**：没有内部服务的探测、客户端、更新源或使用计数。
- **key 只在钥匙串里**：Chat API key 存在登录钥匙串，不写进 settings.json，不出现在进程参数里，设置页也不显示已存的 key。
- **不自动发送**：没有任何东西会自己发出去。
- **只发最少的文字**：Forward 只发光标前的文字；Backward 只发要改写的句子和本行的前后文字。光标后的文字在 Forward 里只用来检查。
- **先查密钥**：发给任何模型之前都先做密钥检查，像密钥或密码就不问。
- **不保存、不记录**：打的字和建议只在内存里。引擎代码不写文件、不写日志、不发指标、不转交（有测试扫描 `completions.rs` 检查这一点）。设置页的状态只有原因词和数字。
- **硬性禁止**（2.7 节）不受任何设置影响。
- **不下载**：从不下载模型或语言包，除非用户自己动手。
- **不改系统设置**：只读取“连按两下空格插入句号”，从不写入（有测试确认没有调用 `CFPreferencesSetAppValue`）。
- **不改权限**：从不运行 `tccutil`，不修改任何隐私权限。Turn On Accessibility… 只弹出系统提示并打开对应面板。
- **不抢焦点**：灰字面板是无边框、不激活、忽略鼠标的浮动面板，不抢源应用的焦点、选区和光标，也不移动指针。
- **不发使用计数**：本周统计只存在本机的 `typing-stats.json`，从不发出。

## 5. 构建、测试与真机测试

### 5.1 需要

Rust、Node 20+、Xcode 的 Swift 工具链（编译 `apple/typist-helper.swift`）、`cargo install tauri-cli`。

### 5.2 测试

```sh
cd src-tauri
cargo test                      # 全部 Rust 测试
cargo test -p typist-core       # 只测一个 crate（或 -p typist-engine）
cd .. && npm test               # Node 测试
```

`README.md` 记录了当前的测试数量。改了 `settings.rs` 的注册表后，用 `TYPIST_UPDATE_GOLDEN=1 cargo test -p typist-core schema_fixture_is_current` 刷新 `tests/fixtures/settings-schema.json`。

手动基准（`--ignored`）：
- `;;` 改写基准（Apple 模型，19 句加 6 句留出）：先构建一次生成助手，然后 `TYPIST_TEST_HELPER=$PWD/binaries/typist-helper-aarch64-apple-darwin TYPIST_REFINE_BENCH=after cargo test -p typist-engine refine_bench -- --ignored --nocapture`。`before` 用旧提示词，`split` 和 `doc` 是其他模式。
- 单句逐步打印：`TYPIST_REFINE_ONE=<光标前文字，含触发符>`。
- 其他路由：`TYPIST_REWRITE_BENCH=ollama cargo test rewrite_bench -- --ignored --nocapture`；`TYPIST_REWRITE_BENCH=chatapi` 时另设 `TYPIST_CHAT_API_URL` 和 `TYPIST_CHAT_API_MODEL`。

### 5.3 构建与签名

```sh
scripts/dev-app.sh              # Typist Dev：src-tauri/target/debug/bundle/macos/Typist Dev.app
scripts/dev-app.sh --release    # Typist：src-tauri/target/release/bundle/macos/Typist.app
```

macOS 把辅助功能权限绑定在应用的签名上。临时签名（`--no-sign`、`codesign -s -`）每次构建都不同，所以每次重建都会丢权限。`scripts/dev-app.sh` 用一个本地自签名的开发证书签名，证书名写在 `scripts/signing.local` 里（不进 git，仓库里有 `scripts/signing.local.example` 作模板），这样重建后辅助功能权限仍然有效：权限匹配的是“这个 bundle id 加这个证书”，以后每次构建都满足，每个 bundle id 只需授权一次。

- 脚本只读取钥匙串和证书，从不修改。签名用的钥匙串只在 `codesign` 运行期间放在用户搜索列表上，结束时（包括失败时）由 trap 把列表恢复成只有 `login.keychain-db`，并锁上那个钥匙串：曾经有一个锁着的自定义钥匙串留在列表上，导致登录时 WindowServer 卡死。
- 同一时间只做一次签名构建，用一个共享锁防止两次构建互相把钥匙串从列表上拿掉。
- 签名步骤之外不要对签名钥匙串运行 `show-keychain-info`、`dump-keychain` 或 `find-identity`：钥匙串锁着时它们会在屏幕上弹出解锁框。
- 签名顺序由内到外：先签助手，再签应用，最后 `codesign --verify --strict`。用 `codesign -dvv "…/Typist.app"` 查看签名者。
- 这个证书只给这台 Mac 上的副本用。给别人用的构建需要正式的签名方案。

### 5.4 真机测试

- 只用 `scripts/dev-app.sh` 构建测试副本，调试构建配合 `TYPIST_DATA_DIR` 使用临时数据目录。
- 不要安装到 /Applications，也不要启动应用，除非负责人要求；另一个对话占着这台 Mac 做真机测试时绝对不要。
- 每次 UI 改动都检查浅色和深色模式，并在报告里说明哪些 UI 规则在真机上检查过。
- 每次 Forward 改动都报告前后的打字速度数据：每次接受省下的按键数、相对纯打字的每分钟字符数、灰字出现到可接受的时间、每个流程的按键或鼠标移动次数。真机测试必须真的接受建议，真机数据优先于模拟数据。
- 权限没生效时，报告并等负责人处理，不要自己改权限。
- 没有 remote，从不 push。

## 6. 已做的产品决定

| 决定 | 内容 |
|---|---|
| 独立应用 | Typist 从另一款应用的输入功能拆出来，成为独立应用和独立仓库（git 历史保留来历） |
| 名称与标识 | bundle id `ink.yelly.typist` / `ink.yelly.typist.dev`，crate `typist-core` / `typist-engine`，助手 `typist-helper`，环境变量 `TYPIST_*` |
| 图标 B | Tab 箭头指向竖线：应用图标为绿色渐变圆角方块上的白色符号，菜单栏为模板图；缺权限时为灰色字形加橙点 |
| Backward / Forward | 布局 A：两个独立开关，Backward 默认开，Forward 默认关；没有 Lab |
| 触发符 | 默认两个空格（句子）/ 三个空格（段落）；系统“双空格句号”开着时 `;;` / `;;;` 同时有效；也可只用 `;;` |
| 翻译 | 先修正并做意思守卫，再用 Apple 的 Translation 翻译；只用已安装语言，从不下载 |
| 改写路由 | 跟随 `typing.with`，默认留在本机；Chat API 只在用户选了它时使用 |
| 只用本机 AI | 去掉了所有公司内部服务的集成（内部聊天客户端、内部网络探测、使用计数、内部主机相关逻辑）；远程模型只剩用户自己配置的 Chat API |
| 应用和网站 | opt-out：默认处处工作，只避开 `typing.off`；菜单栏一键关闭当前应用或网站 |
| 权限 | 只要辅助功能；重建时用本地开发证书签名保住权限 |
| 数据目录 | `Typist` / `TypistDev`，不读写任何其他应用的数据 |
| 首次启动 | 打字功能默认开，等待辅助功能权限 |

## 7. 本文的维护

- 改动行为、按键、设置键、菜单、隐私规则、架构或构建流程时，在同一个提交里更新本文。
- 新增的未验证事项写进第 8 节。验证后从第 8 节移除，把结论写进正文。
- 仓库里的所有文档（本文、`README.md`、`AGENTS.md`）都用简体中文写。不另写重复本文内容的摘要文档。

## 8. 待确认与未解决问题

1. **默认 Auto 不回退到 Ollama。** `typing.with` 没保存过时只用 Apple 的模型；设置页的选项文字写的是 "Auto: Apple's on-device model when ready, else Ollama"。在下拉框里选中已经显示的 Auto 不会触发保存，所以用户很难进入“保存过的 Auto”。是改代码还是改文字，待确认。
2. **Suggest with 放在 Forward 组里，但 Backward 也用它。** Forward 关着时，用户可能想不到改写也由这一项决定。是否调整布局，待确认。
3. **双空格句号的影响范围。** rewrite-2 的测试看到 Chrome 的 textarea 也把两个空格变成了 ". "，不只是 TextEdit、Notes、Mail。提醒文字是否改成“大多数应用”，需要在有权限的情况下真机确认。
4. **⌘→ 在 TextEdit 里没反应。** 第一次真机测试用合成按键试了三次都没生效，需要用真实键盘确认是测试方法的问题还是 bug。
5. **快速双击 Tab 有时只接受一两个词。** 第一次真机测试见过，之后没有确认是否修好。
6. **发布版里 `;;` 预览的 Tab 替换。** release-install 那次测试里 Tab 后文字仍是 "…discuss this;;"，当时焦点可能被移走，未确认。`;;` 的 Esc 在修好的构建上也没确认。
7. **菜单各行没有用真实指针点击验证过**，包括新的 Turn Off / Use Again 行（a316306 之后没有真机测试）。
8. **签名配置。** 签名身份、钥匙串和锁路径正在由另一项清理改动移到 `scripts/signing.local`；本文第 5.3 节按清理后的方式描述。清理落地前，`scripts/dev-app.sh` 仍把这些写在脚本里。
9. **禁止列表。** 另一项清理改动正在从 `completions::DENY` 删掉一个内置的应用排除项；2.7 节按清理后的列表描述。
10. **开机启动。** 没有开机启动的代码、菜单项或设置项。是否加上，待确认。
11. **Chat API 没有真机测过。** 只有单元测试（地址校验、curl 配置里的引号、回答解析）；没有对真实接口发过请求，钥匙串写入和读取也没在设置页里真机试过。
12. **Chat API 设置行的布局** 按样稿 A 做（三行，只在选了 Chat API 时显示），等负责人确认。
13. **分发与更新。** 只有本机构建，没有正式签名、安装包或更新源。
14. **动效规则。** `AGENTS.md` 规定动效约 120 ms 且在“减少动态效果”下关闭；面板目前没有任何动画（`NSWindowAnimationBehavior::None`），这条规则暂时无对象。减少动态效果和 VoiceOver 都没有真机测过。
15. **开关样式。** 设置页的开关画成复选框，不是设计稿的拨动开关。
16. **代码注释里的旧说法。** 部分注释还提到 Lab、卡片（card）或 “Settings > Lab”，和当前行为不符，需要在改代码时顺手清理。
17. **测试数量。** README 里的数字没有在写本文时重跑。
