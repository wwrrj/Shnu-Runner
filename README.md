# SHNU Runner (Rust + Tauri)

基于 **Rust + Tauri 2 + TypeScript** 构建的上海师范大学（奉贤校区）校园体锻打卡桌面客户端。

- **作者**：[wwrrj](https://github.com/wwrrj)
- **项目地址**：https://github.com/wwrrj/Shnu-Runner

## 核心架构特性

- **简洁易用的界面**：Windows 使用无边框自定义标题栏，macOS 使用原生 Overlay 标题栏与系统交通灯按钮；「账号 → 设置 → 开始」单列流程；跑步页大号倒计时 + 打卡点进度 + **实时轨迹地图面板**；成功 / 失败 / 停止都有明确结果页和解决办法；自动跟随系统深浅色。浏览器里 `npm run dev` 预览时会使用模拟数据（`src/api.ts`）。
- **1Hz 拟真轨迹合成引擎 (`src-tauri/src/services/path_synthesizer.rs`)**：采用 P1→P2→P3→P4 顺序串联 + 师大奉贤校区标准跑道多圈渐变变道模型，内置弯道减速、高斯 GPS 位置抖动与步频微幅波动，生成完整 1Hz 轨迹点列上报，支持小程序端历史轨迹回放。
- **实时地图可视化与本地模拟 (`src/track-map.ts`)**：支持跑步过程中的实时位置推进、全程/操场视角切换、实时配速与步频展示，并提供零网络请求的本地路线倍速模拟回放功能。
- **账号凭证获取 (`src-tauri/src/memory_scanner.rs` / `src-tauri/src/macos_proxy.rs`)**：Windows 端通过 Win32 API (`FindWindowW` + `VirtualQueryEx` + `ReadProcessMemory` + Boyer-Moore-Horspool 特征码匹配) 安全提取「体锻打卡」微信小程序用户凭证；macOS 端通过内置一次性本地 HTTPS 监听（仅解密 `cpapp.1lesson.cn`，自动兼容并恢复原有系统代理）一键自动捕获，并支持随时切换手动输入。
- **纯异步 HTTP 引擎 (`src-tauri/src/lib.rs`)**：基于 `reqwest` + `tokio` 实现新建会话、`errCode 10002` 随机路线自动分配重试、`selectRoute` 打卡点拉取、每 5 秒 `saveRunningData` 保活心跳、沿途 4 节点渐进签到与 `insertFinishRunning` 完整轨迹结算。

## 开发与构建命令

```bash
# 1. 安装前端依赖
npm install

# 2. 启动 Tauri 开发预览窗口（Windows / macOS 通用）
npm run tauri dev

# 3. 构建当前平台原生发行版安装包
#    - Windows: .exe / .msi
#    - macOS:   .app / .dmg
npm run tauri build
```
