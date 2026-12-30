# LyricsFloat

> Windows 桌面歌词小工具。

透明、无边框、始终置顶。歌词跟着系统里正在播放的歌走。

<p align="center">
  <a href="https://github.com/YuuLuoLuo/LyricsFloat/releases/latest/download/LyricsFloat.exe">
    <img alt="下载最新版" src="https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD%E6%9C%80%E6%96%B0%E7%89%88-Windows%20x64-2ea44f?style=for-the-badge&logo=windows&logoColor=white">
  </a>
</p>

<p align="center">
  <img alt="平台" src="https://img.shields.io/badge/platform-Windows%2010%2F11-0078D7">
  <img alt="许可" src="https://img.shields.io/badge/license-MIT-green">
</p>

---

## 特性

- **桌面歌词面板**：透明无边框、始终置顶，锁定后点击全部穿透；鼠标靠近浮现、移开淡出。字体、行距、对齐、颜色、描边、阴影、动效、背景和封面取色都能调；上一曲 / 暂停 / 下一曲 / 进度条可各自开关。
- **歌词样式**：旋转、翻译、逐字高亮、封面与曲名信息独立开关任意组合；超长句可自动换行或缩小。
- **任务栏歌词（BETA）**：把当前这一句放到任务栏上，自动避让图标；支持双行（下一句或译文）、专辑封面，悬停才显示媒体控件；全屏时自动让位。
- **歌词自动匹配**：读取系统播放信息，从多个词源取词并本地缓存；视频、网页那种「【4K】某某 - 歌名 官方MV」的长标题也能认出歌名，实验性设置里可以关掉「歌名清洗」。纯音乐占位歌词（如「纯音乐，请欣赏」）整首固定显示，多行时最后一行播完停在最后一行。
- **手动匹配与手选**：搜不到或匹配错了，自己填歌名、歌手搜一条并记住；多条候选时点一条即用，按曲目记住。
- **词源管理**：内置网易云、LRCLIB、lrc.cx，可拖动调整优先级、启停；支持导入本地 `.lrc` 文件夹。
- **自定义在线词源（实验性）**：自己填搜索/歌词 URL 和 JSON 路径，接入任意返回 JSON 的歌词接口；支持请求头、GBK、Base64、反转义，可导入/导出分享。详见 [填写说明](docs/custom-lyric-source.md)。
- **网易云增强（实验性）**：配合 BetterNCM 插件直接读取网易云客户端的播放进度、歌曲信息与原生歌词（含逐字和翻译），接管播放 / 暂停 / 换歌 / 拖动进度，封面缺失自动补齐；插件取不到原生歌词时软件会按歌曲 ID 直接获取，仍失败才回落网易云在线源。插件在软件内一键下载安装与更新，源码在独立的 [插件仓库](https://github.com/YuuLuoLuo/LyricsFloat-ncm-plugin)（GPL-3.0）。未连接或当前播放来源不是网易云时自动回落普通模式。
- **音频可视化**：跟着系统声音跳动的柱状频谱，可垫在歌词下方当背景；歌词隐藏时位置可单独设置。
- **歌词下载**：把当前播放或搜到的歌词存成 `.lrc` 文件，文件名格式可选；首次下载时才在 exe 同目录创建「歌词」文件夹。
- **播放器与系统**：可指定并锁定某个播放器；托盘菜单快速开关；支持开机自启与软件内更新（分段下载、断点续传、SHA-256 校验）。
- **游戏模式（BETA）**：标记过的游戏在前台时自动锁定、收背景、隐藏词板或控件，可按程序单独设置；实验性「音频检测辅助验证」可根据播放器是否真的在出声辅助判断进度。
- **显隐控制**：暂停一段时间后自动隐藏，可勾选要一起隐藏的项目，并支持鼠标悬停定时恢复；无播放时关闭词板；歌词面板与任务栏歌词各有总开关。

## 运行环境

| 项目   | 要求                                            |
| ---- | --------------------------------------------- |
| 操作系统 | Windows 10 1809（build 17763）及以上，推荐 Windows 11 |
| 架构   | x64                                           |
| 运行时  | WebView2 Runtime（Windows 11 自带）               |
| 显示   | 支持 100%~200% 缩放                               |

> 暂不支持 macOS / Linux。

任务栏歌词挂在系统任务栏位置上，第三方任务栏美化工具改了任务栏的话可能显示不出来。

## 下载与安装

点页面顶部的按钮即可下载最新版 `LyricsFloat.exe`。想先看改了什么，打开 [Releases](https://github.com/YuuLuoLuo/LyricsFloat/releases/latest)。

1. 放到任意目录双击运行，绿色免安装。
2. 首次运行会在 `%APPDATA%\com.yuluo.lyricsfloat\` 生成配置、歌词缓存和日志，不用了删掉这个目录即可。
3. 版本号看文件属性 → 详细信息。只有开启「开机自动启动」时才写一条注册表自启项。

提示缺少 WebView2 时，装一下 [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。

## 使用与常见问题

- **播放**：用任意播放器放歌，词板自动认出来；没有播放时显示「等待播放器」。
- **显形 / 拖动**：鼠标移到词板附近，歌词和背景出现；解锁后按住词板拖动，位置会记住，拖宽高滑块时词板临时显形。锁定 / 解锁、关歌词面板、关任务栏歌词都在托盘右键菜单里，双击托盘打开设置。
- **匹配错了**：打开「歌词 → 歌词来源 → 匹配方式 → 手动」，填正确的歌名和歌手搜一条，点一下就用它，这首歌以后都记着；换到下一首自动回到自动匹配，切回「自动」就是删掉这条记录。
- **自定义词源**：在「歌词 → 歌词来源 → 实验性设置 → 自定义在线词源」里添加，填完先点「测试」，通过后保存。配置可以导出成 JSON 分享，别人导入即可使用。
- **任务栏上没有歌**：先看「任务栏歌词」的启用开关；没在播放而开着「无播放时关闭」时本来就不显示。全屏程序会连同任务栏一起盖住，退出全屏自动回来。
- **词板不见了**：多半是锁定了，或者被拖到了屏幕外面。托盘右键菜单解锁，或「歌词面板 → 常规 → 词板位置 → 移回屏幕中央」。
- **歌词慢半句或对不上**：「歌词 → 歌词来源 → 时钟偏移 → 时间偏移」微调，范围 ±3000 ms。很多歌都偏的话，多半是播放器上报的进度有延迟。
- **本地歌词**：把 `.lrc` 文件拖进设置窗口即可使用；也可以在「歌词 → 歌词来源 → 词源管理」导入本地文件夹，或到「歌词下载」页把在线歌词存成文件。
- **封面显示不出来**：封面来自播放器上报的缩略图，部分播放器不提供，此时显示一格占位；网易云增强接管时由插件提供，失败会回落系统会话的封面。
- **网易云增强没连上**：见下一节；装好或更新插件后需要重启网易云音乐，BetterNCM 里要启用该插件并打开配置页的「启用数据桥」。
- **杀毒软件报毒**：未签名的自编译 exe 常见误报，可以自己构建，或加入白名单。

## 支持的播放器

LyricsFloat 读的是 Windows 系统媒体控件（SMTC），也就是按媒体键时任务栏弹出的「正在播放」。

- **直接可用**：网易云音乐、QQ 音乐、酷狗音乐、Spotify、Apple Music（Windows 版）等。  
  **网易云音乐只有高版本原生支持 SMTC；版本较老（如 2.10.x）可开启下方的「网易云增强」。**
- **需要打开媒体键 / 系统集成**：PotPlayer、AIMP、JRiver。
- **网页播放**：Chrome 或 Edge 里播 YouTube、Bilibili、网易云网页版也会上报。
- **读不到**：播放器没有实现 SMTC，或被系统关掉了媒体键支持。
- **多个播放器同时在跑**：默认跟随正在播放的那个；可在「歌词 → 歌词来源 → 播放与歌词」里指定并锁定。

## 网易云增强（可选，实验性）

借助 [BetterNCM](https://github.com/std-microblock/chromatic/tree/v2?tab=readme-ov-file) 插件，让网易云音乐（2.10.x）也能被歌词跟随，并使用客户端原生歌词。

1. 网易云安装好 BetterNCM；
2. 打开「设置 → 歌词 → 歌词来源 → 实验性设置 → 网易云增强」，点「下载安装」，读完风险提示后确认（首次需等 8 秒；已安装后的重新安装 / 更新不用等）；
3. 软件会把插件包下载到自己的数据目录，校验通过后放进 BetterNCM 的插件目录，并清掉临时文件；
4. 重启网易云音乐，在 BetterNCM 插件管理里确认「LyricsFloat 网易云增强」已启用，打开它的配置页，确认「启用数据桥」为开启状态（配置页下方有运行状态和最近日志）。

- 接管后歌词来源显示「网易云增强」，直接使用原生歌词，不再对在线词源发起搜索；插件取不到原生歌词时由软件按歌曲 ID 直接获取，仍失败才回落网易云在线源。
- 播放 / 暂停通过网易云自己的播放条按钮切换，软件与网易云状态保持一致。
- 插件源码在独立仓库 [LyricsFloat-ncm-plugin](https://github.com/YuuLuoLuo/LyricsFloat-ncm-plugin)（GPL-3.0），软件内「插件仓库（GitHub）↗」可直达。
- 卸载：在 BetterNCM 管理器里删除该插件，或点「定位到插件位置」后在资源管理器里手动删除 `plugins` 目录下的 `lyricsfloat-enhance-*.plugin`，然后重启网易云。
- 风险：依赖第三方插件框架注入客户端，可能导致崩溃、升级后失效或被安全软件误报，请自行判断是否使用。

## 项目结构

```text
LyricsFloat/
├─ src/                        前端（Vue 3 + TypeScript）
│  ├─ App.vue                  词板入口
│  ├─ views/SettingsApp.vue    设置窗口
│  ├─ components/              词板、媒体控件、频谱、弹窗等界面组件
│  └─ core/                    设置存储、Rust 桥接、歌词解析与匹配、主题
├─ src-tauri/                  后端（Rust + Tauri）
│  └─ src/
│     ├─ window/               词板窗口、悬停交互、层级效果
│     ├─ tray_native.rs        任务栏歌词原生窗口与 Direct2D 绘制
│     ├─ tray_lyrics.rs        任务栏歌词布局、刷新与显隐门控
│     ├─ lyric_engine.rs       后端歌词引擎：取词、时钟、封面与任务栏歌词数据源
│     ├─ lyric_parse.rs        歌词解析：LRC / YRC / 翻译合并 / 偏移
│     ├─ lyrics.rs             歌词匹配与内置词源
│     ├─ custom_source.rs      自定义在线词源（URL 模板与 JSON 路径）
│     ├─ ncm_enhance.rs        网易云增强：本机数据桥、插件下载安装与接管
│     ├─ clean.rs              歌名清洗
│     ├─ net.rs                网络代理与 DNS 兜底
│     ├─ player.rs             系统媒体控件（SMTC）与进度同步
│     ├─ game.rs               游戏模式
│     ├─ updater.rs            软件内更新
│     └─ settings_io.rs        设置读写、导入导出与迁移
├─ docs/                       用户文档（如自定义在线词源填写说明）
├─ scripts/                    打包与开发脚本
├─ .github/workflows/          CI：推送 main 做编译体检，推版本 tag 自动发布
└─ release/                    本地打包产物（不入库）
```

网易云增强的 BetterNCM 插件源码不在本仓库，在独立的 [LyricsFloat-ncm-plugin](https://github.com/YuuLuoLuo/LyricsFloat-ncm-plugin) 仓库（GPL-3.0），由它自动打包发 Release；软件安装 / 更新时从该仓库的 Release 下载 `.plugin` 并校验 SHA-256。

## 技术栈

- **桌面壳**：Tauri 2
- **前端**：Vue 3、TypeScript、Vite、WebView2
- **后端**：Rust，直接调用 Windows API（SMTC、Direct2D / DirectWrite、分层窗口）
- **图标与打包**：单个绿色 exe，无安装程序

## 从源码构建

需要 **Node.js 22+**（CI 使用 24）、**Rust 1.77+**、**Visual Studio 2022 生成工具（含 C++ 与 Windows SDK）**。

```bash
npm install                 # 装前端依赖

# 开发调试（两个终端）
npm run dev                 # Vite 开发服务器 127.0.0.1:1420
cargo run --manifest-path src-tauri/Cargo.toml

# 运行测试
cargo test --lib --manifest-path src-tauri/Cargo.toml

# 发布构建
bash scripts/pack.sh        # 产物：release/LyricsFloat.exe
```

Windows 下 cargo 找不到 MSVC 环境时，先执行 `source scripts/msvc-env.sh`。

推送代码到 `main` 后，GitHub Actions 会在干净的 Windows 环境自动编译体检；推送版本 tag（`v<版本号>`）时会自动构建并发布 Release。

## 贡献与反馈

- 问题反馈：到 [Issues](https://github.com/YuuLuoLuo/LyricsFloat/issues) 提，请优先用「问题反馈 / 建议反馈」模板；提交前先搜一下是否已有相同问题。日志可在设置页导出，也在 `%APPDATA%\com.yuluo.lyricsfloat\logs\session.log`。
- 参与开发：欢迎 Fork 后提 Pull Request。改动请保持一个功能一次提交，并确保 `cargo test --lib` 通过。
- 网易云增强插件的问题同样可以在本仓库反馈；插件源码与打包在 [LyricsFloat-ncm-plugin](https://github.com/YuuLuoLuo/LyricsFloat-ncm-plugin)。
- 功能建议与排期同样走 Issues。

## 许可协议

[MIT](LICENSE)

## 关于

- 作者：**羽洛洛 With DeepSeek**
- 内置歌词来自网易云音乐、LRCLIB、lrc.cx 等平台的公开接口，也支持用户自定义的在线词源；歌词版权归各平台与版权方所有。本工具只在本地展示和缓存。
- 网易云增强依赖第三方项目 [BetterNCM](https://github.com/std-microblock/chromatic/tree/v2?tab=readme-ov-file)，与其无隶属关系。
- 基于 [Tauri](https://tauri.app)、[Vue](https://vuejs.org)、[Vite](https://vitejs.dev) 构建。
