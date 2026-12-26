# CapySwitch Plus

管理通过 ChatGPT 登录的 Codex 桌面账号。主界面只有「账号」和「额度」两页，支持托盘切换、用量浮窗、北京时间定时发送和重置动态。独立维护的社区项目，与 OpenAI 及上游开发者无隶属关系。

![账号面板，演示数据](docs/accounts.png)

## 使用

1. 安装并登录 Codex 桌面版。先退出其他切号软件，再启动本程序。在「账号」确认当前登录，通过「添加账号」保存其他本人有权使用的账号。切换前请保存正在进行的工作，默认切换后重启 Codex。
2. 「设置 → 定时发送短消息」默认关闭。先点「调整」，选择「仅当前 Plus」或「所有已保存的 Plus」，设置首条时间、截止时间和仅工作日，点「确定」后按需打开开关。工作日按周一至周五计算。所有 Plus 模式会自动纳入以后添加的 Plus，排除其他套餐及需要重新登录的账号。
3. Windows 的「登录时启动到托盘」和「定时发送短消息」是两个独立的开关，默认都关闭。登录自启只运行原生托盘，点开主窗口或浮窗才加载 WebView2。关闭窗口会释放对应的网页界面。托盘菜单「退出」会完全停止调度。关机、休眠或完全退出时无法发送。
4. 「额度 → 重置动态」打开时查询公开公告和当前账号。可预约一次只读复核，有新鲜预告时按预告，否则按本人已用窗口的最近到期时间。到点查届时的当前账号，迟到 15 分钟跳过。订阅到期、重置卡与额度以本人账号返回为准。

![定时发送设置，演示数据](docs/schedule.png)

| 北京时间首条 | 22:00 前的计划检查点 |
| --- | --- |
| 06:30（默认） | 06:30 · 11:30 · 16:30 · 21:30 |
| 07:00 | 07:00 · 12:00 · 17:00 |
| 08:30 | 08:30 · 13:30 · 18:30 |

截止时间本身不发送。07:00 开始若希望覆盖 22:00，可将截止设为 22:30。启用定时发送后，晚开机或睡眠恢复时只补查时段内最近一个尚未处理的节点。例如 13:35 启动时检查 11:30 这一轮，已有窗口就按实际到期时间顺延。重复打开不会重复发送。

如果补发恰好赶上下个节点，同一账号会把这次检查推迟到距上次尝试至少 3 分钟，再读取额度。这样可以避开刚发送后已用量仍显示 0% 的时段。推迟后超过截止时间就跳过，其他账号仍按各自的时间检查。

## 发送会发生什么

应用无法指定服务端重置时刻或增加额度。每个节点会在所选范围内逐个核对账号、5 小时窗口和周额度。已有窗口就等实际到期后 10 秒再查，超过截止时间则跳过。套餐不匹配、周额度耗尽或无法确认状态时跳过。每个账号每日最多四个计划节点，实际时间可能随服务端窗口后移。

所有 Plus 模式逐个处理，分别保存上次尝试和下次复核时间。无需切换前台登录。每次调用会建立临时目录，通过本机标准输入管道向官方 Codex app-server 提供临时授权，不传递刷新令牌。应用仍负责登录续期。独立登录失败时跳过该账号，不回退到前台登录。

判断空闲后，应用通过 Codex 桌面版附带的 CLI 发出一次要求回复 OK 的真实请求。使用临时会话、空工作目录、只读沙箱和低推理级别，当前指定模型为 `gpt-5.6-luna`。**会消耗额度**，CLI 上下文也有开销。模型或参数不可用时可能失败。发送前记录本次尝试，90 秒超时，同一节点不会盲目重试。仅在请求成功完成并收到 OK 后显示已发送，再核对服务端窗口。额度显示 0% 时也可能已经开始计时。

公告和预约复核不会触发发送、切号或用卡。原有的到限自动切换、续任务和自动使用重置卡是独立的可选功能，默认关闭。请遵守服务条款，仅管理有权使用的账号。参阅 [OpenAI 用量说明](https://help.openai.com/en/articles/20001516-managing-usage-with-gpt-6-astra-in-chatgpt-and-codex)及 [Codex 重置说明](https://help.openai.com/zh-hans-cn/articles/20001498-how-resets-work-in-codex)。

![重置动态，演示数据](docs/notices.png)

## 数据与隐私

- Windows 的独立账号库位于 `%APPDATA%\capyswitch-plus`，已保存凭据使用 DPAPI。macOS 使用独立应用数据目录和钥匙串。不会自动迁入上游的账号列表。
- 正式版会使用实际的 `CODEX_HOME`，默认是 `~/.codex`。启动时会将 `config.toml` 的 `cli_auth_credentials_store` 设为 `"file"`，改动已有文件前会备份。切号会改写当前登录文件。请妥善保护该目录、迁移文件和账号索引，不要贴到 Issue。
- 登录、额度查询、凭据续期及短消息使用 OpenAI 服务。后台刷新和备用账号保活默认开启，可在设置中关闭。版本检查访问本仓库的 GitHub Releases。公开公告请求不携带账号或登录凭据，网站仍能看到常规网络请求信息。

## 从源码运行

Windows x64 需要 Rust stable MSVC、Visual Studio C++ 构建工具、Windows SDK 和 WebView2。前端为静态文件，直接构建桌面程序即可。

```powershell
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
.\src-tauri\target\release\capyswitch-plus.exe
```

开发验证另需 Node.js 和 npm。调试版与 `--smoke-test` 使用隔离目录。真实账号测试默认跳过。Windows 为主要验证平台，macOS 构建和真实到期后的自动发送尚待验证。

```powershell
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo run --release --locked --manifest-path src-tauri/Cargo.toml -- --smoke-test
npm ci
npx playwright install chromium
npm run test:ui
```

## 来源与许可

基于 GboyCode 的 [CodexAuth Switch 0.2.8](https://github.com/GboyCode/CodexAuth/tree/dca5ac29ffddba12e46e35a107f041bfe8f6dcba) 开发，沿用账号管理、切换恢复、额度、界面、图标和测试代码。定时发送与重置动态从针对 [CapySwitch 0.3.4](https://github.com/GboyCode/CodexAuth/tree/ddc82e1fc52ee97c4e8000cefc26d0924fcb22c0) 的本地改动移植。本仓库独立维护，保留原作者版权声明，采用 [MIT 许可证](LICENSE)。名称和商标归各自权利人所有。

- 多账号模式直接调用 [OpenAI Codex](https://github.com/openai/codex) 的 [app-server](https://developers.openai.com/codex/app-server/) 和实验性外部登录功能。依赖桌面版所带 CLI 的协议支持。沿用上游 CapySwitch 的账号库、额度查询、续期和本机进程通信。
- 多账号调度参考 [Cockpit Tools 1.6.9](https://github.com/jlcodes99/cockpit-tools/tree/c3f2a914fabe468b95eba647b4ea113cc76ab356)（[Rust 包标记 CC-BY-NC-SA-4.0](https://github.com/jlcodes99/cockpit-tools/blob/c3f2a914fabe468b95eba647b4ea113cc76ab356/src-tauri/Cargo.toml)），未复制其源代码。其他设计参考包括 [CCLimitPing](https://github.com/wavever/CCLimitPing)、[codex-keepalive](https://github.com/elunez/codex-keepalive) 和 [Codex Switcher](https://github.com/wwrrj/Codex-Switcher)。未打包这些工具。
- 公告来自 [Reset Tracker](https://reset-tracker.com/codex/history/) 的 [RSS](https://reset-tracker.com/codex/feed.xml) 和 [Codex Reset Observatory](https://codex.gussuriworks.com/) 的[公开接口](https://codex.gussuriworks.com/api/current?locale=en)。预告可能过期，失效时会提示。
- 依赖及版本见 [Cargo.lock](src-tauri/Cargo.lock) 和 [package-lock.json](package-lock.json)。本项目不分发 Codex 客户端或 CLI。
