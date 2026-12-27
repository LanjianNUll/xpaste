# Xpaste

<div align="center">

一款现代化的跨平台剪贴板历史、片段拼装、截图与端到端加密同步管理工具。

![License](https://img.shields.io/badge/license-MIT-blue.svg)
![Tauri](https://img.shields.io/badge/Tauri-2.0-orange.svg)
![Vue](https://img.shields.io/badge/Vue-3.x-green.svg)

[功能特性](#功能特性) • [快速开始](#快速开始) • [使用说明](#使用说明) • [技术栈](#技术栈) • [贡献指南](#贡献指南)

</div>

## 📸 预览

- **主窗口**：完整的剪贴板历史、收藏夹、历史管理、外观与同步设置界面
- **快捷窗口**：轻量级快速访问面板（Windows 默认 `Win+V`，macOS 默认 `Cmd+Shift+V`）
- **片段编辑器**：紧贴快捷面板右侧展开，支持从历史点击插入芯片并一键拼接粘贴
- **截图与标注**：多屏兼容区域截图，支持矩形、箭头、马赛克、画笔、文字标注
- **系统托盘**：后台低占用运行，单实例保护，随时唤起

## ✨ 功能特性

### 核心功能

- 🎯 **实时监控** - 事件驱动（Windows）与 changeCount 门控（macOS）自动捕获剪贴板变化
- 📋 **多格式支持** - 文本、图片、HTML、颜色值、文件与文件夹路径
- ⭐ **独立收藏夹** - 常用内容一键收藏，不受历史条数上限与清理影响
- ✍️ **片段编辑器** - 在快捷面板旁直接编辑并拼装多条剪贴板记录，支持一键粘贴回原应用
- ✂️ **截图与标注** - 全局热键触发区域截图，内置矩形/箭头/马赛克/画笔/文字工具，直接写入剪贴板
- 🔍 **智能搜索与日期筛选** - 关键字高亮检索，支持今天/昨天/前天/自定义日期范围/全部时间

### 多设备加密同步

- 🔐 **端到端加密** - 默认生成 128-bit 高熵同步码（`XP2-...`），基于 HKDF + AES-256-GCM 本地加密，兼容旧版 `XP1-` 与 6 位数字码
- 📡 **局域网直连 + 中继并行** - 局域网广播与 TCP 推送附带 HMAC-SHA256 防伪造与防重放；支持手动添加对端 IP、网络体检、按对端独立水位与双向/只发/只收模式
- 🖼️ **可选图片同步** - 默认仅同步文字；开启后自动压缩并加密同步图片

### 历史管理

- 📊 **分页管理** - 多维度筛选（时间、分类、关键字）与实时分类统计
- 🗑️ **灵活清理** - 单条复制/删除、批量删除、按分类（链接/文本/图片/文件/文件夹）删除、按日期或清空全部
- 🖼️ **原图预览** - 支持滚轮缩放、拖拽平移与键盘快捷键操作

### 主题与皮肤

- 🌗 **浅色 / 深色 / 跟随系统** - 全窗口（主窗口、快捷面板、编辑器）实时同步且首屏无白屏闪烁
- 🎨 **多套内置皮肤与自定义皮肤** - 支持实景照片与纯 CSS 渐变背景、自定义主题色与本地背景图、背景粒子动效（后台隐藏自动暂停节能）

### 自动更新与系统集成

- 🔄 **签名自动更新** - 基于 Tauri updater + minisign 签名校验，内置更新日志与一键重启安装
- ⌨️ **可视化热键录制** - 支持快捷面板热键与截图热键独立自定义与冲突校验
- 🔒 **安全默认配置** - 严格 CSP 策略、窗口最小权限拆分、单实例保护、安全复制敏感同步码（不写入历史）

## 🚀 快速开始

### 前置要求

- Node.js 20+
- Rust 1.78+
- pnpm 9+
- **macOS 额外需要**：Xcode Command Line Tools（`xcode-select --install`）

### 安装依赖与开发运行

```bash
# 安装前端依赖
pnpm install

# 前端类型检查与测试
pnpm run typecheck
pnpm test

# Rust 单元测试
cd src-tauri && cargo test

# 启动开发模式
pnpm tauri dev
```

### 构建发布

```bash
# 构建生产版本
pnpm tauri build

# macOS 仅构建 .app（本地快速验证）
pnpm tauri build -- --bundles app
```

### 发布新版本（自动）

版本号统一记录在 4 个文件中，使用脚本一键对齐：

```bash
pnpm version:bump 2.5.5      # 同步更新 package.json / tauri.conf.json / Cargo.toml / Cargo.lock
git commit -am "chore: release v2.5.5"
git push
```

推送后 [`.github/workflows/release.yml`](.github/workflows/release.yml) 会自动执行类型检查与测试、构建 Windows 安装包/便携版及 macOS 双架构（Intel x64 + Apple Silicon ARM64）dmg，生成更新日志并发布 GitHub Release。

## 📖 使用说明

### 系统托盘

- **左键点击** - 显示并聚焦主窗口
- **右键菜单** - 显示主窗口 / 退出应用

### 快捷键

- **快捷面板**：Windows 默认 `Win+V`，macOS 默认 `Cmd+Shift+V`
- **区域截图**：Windows 默认 `Alt+Shift+A`，macOS 默认 `Cmd+Shift+X`
- 在主窗口 **设置 → 通用** 中点击热键框直接按下目标组合键即可录制，支持 `Ctrl` / `Cmd(Win)` / `Alt(Option)` / `Shift` + `A-Z`，保存后即时生效。

### 自动更新与维护者签名配置

客户端检查远端 `https://github.com/LanjianNUll/xpaste/releases/latest/download/latest.json` 并通过 minisign 公钥校验后下载安装（仅对 NSIS 安装版 / 已签名 macOS 版生效；便携版直接下载新版 zip 覆盖即可）。

维护者可在仓库 **Settings → Secrets and variables → Actions** 配置：

| Secret 名 | 说明 |
| --- | --- |
| `TAURI_SIGNING_PRIVATE_KEY` | Tauri updater minisign 私钥内容 |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | 私钥密码（无密码可留空） |
| `APPLE_CERTIFICATE` / `APPLE_CERTIFICATE_PASSWORD` / `APPLE_SIGNING_IDENTITY` | macOS Developer ID 签名证书与身份 |
| `APPLE_ID` / `APPLE_PASSWORD` / `APPLE_TEAM_ID` | macOS Apple 公证凭据 |

## 🛠️ 技术栈

- **前端**：Vue 3 + TypeScript + Element Plus + Vite
- **后端**：Tauri 2.0 + Rust + SQLite (`sqlx`) + `arboard` + `image` + `tokio`
- **同步加密**：WebCrypto (`PBKDF2` / `HKDF` / `AES-256-GCM`) + Rust `HMAC-SHA256`

## 📁 项目结构

```text
xpaste/
├── public/                 # 静态脚本（theme-init.js 首屏无闪烁主题初始化）
├── src/                    # 前端源码
│   ├── components/         # 组件（FavoritesView / HistoryManager / EditorWindow / CaptureOverlay / SyncSettings / SettingsShell / ThemeSettings / ImageViewer）
│   ├── services/           # 业务服务（api / sync / theme / scenery / ambient / update / platform）
│   ├── utils/              # 公共纯函数（clipboardFormat 等）
│   ├── styles/             # 主题与样式
│   ├── App.vue             # 主窗口
│   └── PopupWindow.vue     # 快捷面板
├── src-tauri/              # Tauri Rust 后端
│   ├── src/                # main / clipboard / db / sdk / lan_sync / capture / window_controller / keyboard_hook / macos / classify / models
│   └── capabilities/       # 窗口最小权限声明（default.json / overlays.json）
├── scripts/                # 版本号对齐、更新日志生成与前端单元测试脚本
└── .github/workflows/      # CI/CD 自动校验与多平台发版流程
```

## 🤝 贡献指南

1. Fork 本仓库并创建特性分支
2. 提交前请确保 `pnpm run typecheck`、`pnpm test`、`pnpm run build` 与 `cargo test` 全部通过
3. 提交 Pull Request 并附上清晰的变更说明

## 🐛 问题反馈

遇到问题或有功能建议，欢迎在 [GitHub Issues](https://github.com/LanjianNUll/xpaste/issues) 提交，并附上操作系统版本、应用版本及复现步骤。

## 📄 许可证

本项目采用 MIT 许可证，详见 [LICENSE](LICENSE)。

## 🙏 致谢

- [Tauri](https://tauri.app/) / [Vue.js](https://vuejs.org/) / [Element Plus](https://element-plus.org/) / [arboard](https://github.com/1Password/arboard)
- 皮肤背景照片来自 [Pixabay](https://pixabay.com/)，来源与许可见 [`src/assets/skins/CREDITS.md`](src/assets/skins/CREDITS.md)

---

<div align="center">

Made with ❤️ by Xpaste

[报告问题](https://github.com/LanjianNUll/xpaste/issues) • [请求功能](https://github.com/LanjianNUll/xpaste/issues/new?labels=enhancement)

</div>
