# CapySwitch Plus

管理通过 ChatGPT 登录的 Codex 桌面账号。主界面只有「账号」和「额度」两页，支持托盘切换、用量浮窗、北京时间定时发送和重置动态。独立维护的社区项目，与 OpenAI 及上游开发者无隶属关系。

![账号面板，演示数据](docs/accounts.png)

## 使用

1. 安装并登录 Codex 桌面版。先退出其他切号软件，再启动本程序。在「账号」确认当前登录，通过「添加账号」保存其他本人有权使用的账号。切换前请保存正在进行的工作，默认切换后重启 Codex。
2. 在「设置 → 定时发送短消息」打开开关。此功能**默认关闭，只针对当前登录且已保存的 ChatGPT Plus 账号**。在「调整」里改首条、截止时间或仅工作日，点「确定」即可。工作日按周一至周五计算。
3. 保持应用运行，可收至托盘。需要随系统启动时，在设置中启用「登录时启动」。关机、休眠或完全退出时无法发送。
4. 「额度 → 重置动态」打开时查询公开公告和当前账号。可预约一次只读复核，有新鲜预告时按预告，否则按本人已用窗口的最近到期时间。到点查届时的当前账号，迟到 15 分钟跳过。订阅到期、重置卡与额度以本人账号返回为准。

![定时发送设置，演示数据](docs/schedule.png)

| 北京时间首条 | 22:00 前的计划检查点 |
| --- | --- |
| 06:30（默认） | 06:30 · 11:30 · 16:30 · 21:30 |
| 07:00 | 07:00 · 12:00 · 17:00 |
| 08:30 | 08:30 · 13:30 · 18:30 |

截止时间本身不发送。07:00 开始若希望覆盖 22:00，可将截止设为 22:30。首条可在上午 10 点前补查，其他节点只补查 15 分钟。

## 发送会发生什么

应用无法指定服务端重置时刻或增加额度。每个节点先检查当前账号、5 小时窗口和周额度。已有窗口就等实际到期后 10 秒再查，超过截止时间则跳过。套餐不匹配、周额度耗尽或无法确认状态时跳过。每日最多四个计划节点，实际时间可能随服务端窗口后移。

判断空闲后，应用通过 Codex 桌面版附带的 CLI 发出一次要求回复 OK 的真实请求。使用临时会话、空工作目录、只读沙箱和低推理级别，当前指定模型为 `gpt-5.6-luna`。**会消耗额度**，CLI 上下文也有开销。模型或参数不可用时可能失败。发送前记录本次尝试，90 秒超时，同一节点不会盲目重试。收到回复后再核对服务端窗口，0% 取整可能带来判断误差。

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

- 设计参考包括 [Cockpit Tools](https://github.com/jlcodes99/cockpit-tools)、[CCLimitPing](https://github.com/wavever/CCLimitPing)、[codex-keepalive](https://github.com/elunez/codex-keepalive) 和 [Codex Switcher](https://github.com/wwrrj/Codex-Switcher)。未打包这些工具。
- 公告来自 [Reset Tracker](https://reset-tracker.com/codex/history/) 的 [RSS](https://reset-tracker.com/codex/feed.xml) 和 [Codex Reset Observatory](https://codex.gussuriworks.com/) 的[公开接口](https://codex.gussuriworks.com/api/current?locale=en)。预告可能过期，失效时会提示。
- 依赖及版本见 [Cargo.lock](src-tauri/Cargo.lock) 和 [package-lock.json](package-lock.json)。本项目不分发 Codex 客户端或 CLI。
