# LyricsFloat

> Windows 桌面歌词小工具。

透明、无边框、始终置顶。歌词跟着系统里正在播放的歌走。

<p align="center">  
  [  
&#x20;   \<img alt="下载最新版" src="https://img.shields.io/badge/%E4%B8%8B%E8%BD%BD%E6%9C%80%E6%96%B0%E7%89%88-Windows%20x64-2ea44f?style=for-the-badge\&logo=windows\&logoColor=white">  
&#x20; ](https://github.com/YuuLuoLuo/LyricsFloat/releases/latest/download/LyricsFloat.exe)  
</p>

<p align="center">  
  <img alt="平台" src="https://img.shields.io/badge/platform-Windows%2010%2F11-0078D7">  
  <img alt="许可" src="https://img.shields.io/badge/license-MIT-green">  
</p>

---

## 特性

- **常驻桌面**：透明无边框，总在最前。锁定时鼠标点击全部穿透。
- **任务栏歌词（BETA）**：把当前这一句放到任务栏上，自动避让图标；全屏时自动让位。可显示双行（下一句或译文）、专辑封面，鼠标停留才冒出媒体控件。
- **悬停显形**：鼠标靠近才出现，移开淡出。
- **歌词自动匹配**：读取系统播放信息，从多个曲库取词，结果存本地。  
  视频、网页那种「【4K】某某 - 歌名 官方MV」的长标题也能认出歌名。
- **手动匹配**：搜不到或匹配错了，自己填歌名、歌手搜一条，这首歌下次还用它。
- **本地歌词源**：导入一个文件夹，里面的 `.lrc` 一起参与匹配。
- **手选歌词**：一次搜出多条时点一条就用它，按曲目记住。
- **多种歌词样式**：旋转、翻译、逐字高亮、封面与曲名，四个开关任意组合；超宽句可自动换行。
- **歌词信息可按项开关**：封面、歌名、歌手各自独立；只剩一项时那一行居中独占。
- **媒体控件独立开关**：上一曲 / 暂停 / 下一曲 / 进度条各管各的，只留进度条也行。
- **音乐响应（BETA）**：跟着系统声音跳动的柱状频谱，可垫在歌词下面当背景。
- **封面取色**：字色与背景从专辑封面取色，深浅可调。
- **可调样式**：字体、行距、对齐、颜色、描边、阴影、动效、背景。
- **暂停自动隐藏**：暂停一段时间后收起，时间自己填。
- **无播放时关闭词板**：没在播或没歌词时，整个窗口收起。
- **歌词面板总开关**：不用时一键收起，相关设置一并禁用。
- **多个播放器**：可以只认其中一个，并把它锁住。
- **歌词下载**：把当前播放（或搜到的）歌词存成 `.lrc` 文件。
- **游戏模式（BETA）**：标记过的游戏在前台时，自动锁定、收背景、禁用控件；可按程序单独设置。
- **软件内更新**：设置里直接下载新版，重启后自动替换。
- **托盘操作**：双击打开设置，右键菜单里锁定词板、开关歌词面板与任务栏歌词。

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

点页面顶部的按钮即可下载最新版 `LyricsFloat.exe`。  
想先看改了什么，打开 [Releases](https://github.com/YuuLuoLuo/LyricsFloat/releases/latest)。

1. 放到任意目录双击运行，绿色免安装。
2. 首次运行会在 `%APPDATA%\com.yuluo.lyricsfloat\` 生成配置、歌词缓存和日志。不用了删掉这个目录即可。

版本号在文件属性里：右键 → 属性 → 详细信息。只有开启「开机自动启动」时才写一条注册表自启项。

提示缺少 WebView2 时，装一下 [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。

## 使用与常见问题

- **播放**：用任意播放器放歌，词板自动认出来。没有播放时显示「等待播放器」。
- **显形**：鼠标移到词板附近，歌词和背景出现；移开淡出。锁定后不响应。
- **锁定 / 设置**：托盘双击打开设置；锁定 / 解锁、关歌词面板、关任务栏歌词都在右键菜单里。
- **拖动与调尺寸**：解锁后按住词板拖动，位置会记住；拖宽高滑块时词板临时显形，方便对齐。
- **匹配错了**：曲库里的同名、翻唱、蹭名条目不少。打开「歌词 → 歌词来源 → 匹配方式 → 手动」，填正确的歌名和歌手搜一条，  
  点一下就用它，这首歌以后都记着，换到下一首自动回到自动匹配；点回「自动」就是删掉这条记录。
- **任务栏上没有歌**：先看「任务栏歌词」的启用开关；没在播放而开着「无播放时关闭」时本来就不显示。  
  全屏程序会连同任务栏一起盖住，退出全屏自动回来。
- **词板不见了**：多半是锁定了，或者被拖到了屏幕外面。托盘右键菜单里解锁，或「歌词面板 → 常规 → 词板位置 → 移回屏幕中央」。
- **歌词慢半句或对不上**：「歌词 → 歌词来源 → 时钟偏移 → 时间偏移」微调，范围 ±3000 ms。很多歌都偏的话，  
  多半是播放器上报的进度有延迟。
- **本地歌词**：把 `.lrc` 文件拖进设置窗即可使用；也可以在「歌词 → 歌词来源 → 词源管理」导入本地词源，  
  或到「歌词下载」页把在线歌词存成文件。
- **封面显示不出来**：封面来自播放器上报的缩略图，部分播放器不提供，此时显示一格占位。
- **杀毒软件报毒**：未签名的自编译 exe 常见误报，可以自己构建，或加入白名单。

## 支持的播放器

LyricsFloat 读的是 Windows 系统媒体控件（SMTC），也就是按媒体键时任务栏弹出的「正在播放」。

- **直接可用**：网易云音乐、QQ 音乐、酷狗音乐、Spotify、Apple Music（Windows 版）等。  
  **网易云音乐只有高版本原生支持 SMTC，低版本需要第三方插件才能上报。**
- **需要打开媒体键 / 系统集成**：PotPlayer、AIMP、JRiver。
- **网页播放**：Chrome 或 Edge 里播 YouTube、Bilibili、网易云网页版也会上报。
- **读不到**：播放器没有实现 SMTC，或被系统关掉了媒体键支持。
- **多个播放器同时在跑**：默认跟随正在播放的那个；可在「歌词 → 歌词来源 → 播放与歌词」里指定，还能锁定。

## 项目结构

```text
LyricsFloat/
├─ src/                        前端（Vue 3 + TypeScript）
│  ├─ App.vue                  词板入口
│  ├─ views/SettingsApp.vue    设置窗口
│  ├─ components/              词板、媒体控件、频谱等界面组件
│  └─ core/                    设置存储、Rust 桥接、歌词解析与匹配、主题
├─ src-tauri/                  后端（Rust + Tauri）
│  └─ src/
│     ├─ window/               词板窗口、悬停交互、层级效果
│     ├─ tray_native.rs        任务栏歌词原生窗口与 Direct2D 绘制
│     ├─ tray_lyrics.rs        任务栏歌词布局、刷新与显隐门控
│     ├─ lyrics.rs / net.rs    歌词匹配、在线词源与网络请求
│     ├─ player.rs             系统媒体控件（SMTC）
│     ├─ game.rs               游戏模式
│     ├─ updater.rs            软件内更新
│     └─ settings_io.rs        设置读写与迁移
├─ scripts/                    打包与开发脚本
├─ .github/workflows/          CI：推送 main 时自动编译体检
└─ release/                    本地打包产物（不入库）
```

## 技术栈

- **桌面壳**：Tauri 2
- **前端**：Vue 3、TypeScript、Vite、WebView2
- **后端**：Rust，直接调用 Windows API（SMTC、Direct2D / DirectWrite、分层窗口）
- **图标与打包**：单个绿色 exe，无安装程序

## 从源码构建

需要 **Node.js 20+**、**Rust 1.77+**、**Visual Studio 2022 生成工具（含 C++ 与 Windows SDK）**。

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

推送代码到 `main` 后，GitHub Actions 会在干净的 Windows 环境里自动编译一遍，只做体检，不发布版本。

## 贡献与反馈

- 问题反馈：到 [Issues](https://github.com/YuuLuoLuo/LyricsFloat/issues) 提，附上版本号、系统版本和复现步骤；  
  日志在 `%APPDATA%\com.yuluo.lyricsfloat\logs\session.log`。
- 参与开发：欢迎 Fork 后提 Pull Request。改动请保持一个功能一次提交，并确保 `cargo test --lib` 通过。
- 需求与排期：功能建议同样走 Issues。

## 许可协议

[MIT](LICENSE)

## 关于

- 作者：**羽洛洛 With DeepSeek**
- 歌词来自网易云音乐、QQ 音乐、[lrclib](https://lrclib.net) 等平台的公开接口，版权归各平台与版权方所有。本工具只在本地展示和缓存。
- 基于 [Tauri](https://tauri.app)、[Vue](https://vuejs.org)、[Vite](https://vitejs.dev) 构建。

