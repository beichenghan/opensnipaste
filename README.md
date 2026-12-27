# OpenSnipaste

[![Windows CI](https://github.com/beichenghan/opensnipaste/actions/workflows/ci.yml/badge.svg)](https://github.com/beichenghan/opensnipaste/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform: Windows 10/11](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6.svg)](#)

使用纯 **Rust + 原生 Win32 API (`windows-rs`) + `tiny-skia` + `egui` (`eframe`/`glow`)** 打造的轻量级开源截屏、标注、贴图与离线文字识别工具（对标 Snipaste 核心体验）。

- **单文件零依赖**：静态链接 MSVC CRT（`+crt-static`），内嵌高清多分辨率图标与 Per-Monitor DPI V2 清单，无需安装 VC++ 运行库、.NET、WebView2 或任何第三方 DLL，复制到任意 64 位 Windows 10 / 11 电脑双击即用（约 **7.5 MB**，后台常驻内存仅 **~12 MB**）。
- **免配置内置离线 OCR**：内置 Windows 原生离线 OCR 引擎 + `Gray8` 暗黑模式自动反色 + 锐化放大 + **双尺度一致性置信度过滤**，无需部署外部服务，左图右文对照 + 9 种排版组合。

---

## 核心特性

### 1. 截屏引擎（Snip）
- **多屏高 DPI 瞬时冻屏**：支持多显示器（含负坐标副屏）与 Per-Monitor DPI V2。
- **窗口与子控件智能识框**：截屏瞬间通过 DWM 真实边界（`DWMWA_EXTENDED_FRAME_BOUNDS`）+ `EnumChildWindows` 预采集顶层窗口与子控件，滚轮 / `Tab` 逐层切换。
- **像素级微调**：`W/A/S/D` 1px 微调光标、方向键微调选区、`Shift` 锁定 1:1 正方形、`Ctrl+A` 全屏选中。
- **9× 实时放大镜 & 取色器**：显示坐标、尺寸、色块与色值，`Shift` 切换 `HEX / RGB / HSL`，`C` 一键复制色值。
- **截图历史回溯**：截屏界面按 `,` / `.` 随时回放并二次编辑历史截图；同时支持延时截屏、重复上次截屏、框选松手即复制。

### 2. 全套矢量标注工具栏
- 矩形（空心/实心）、椭圆（空心/实心）、直线（`Shift` 45° 对齐）、渐细实心箭头、画笔、半透明记号笔、**马赛克**（画笔/矩形双模式）、**高斯模糊**（画笔/矩形双模式）、行内中英文文字标注、自动递增序号徽章（`1, 2, 3...`）、橡皮擦。
- 支持选中已绘制图形拖动位置、`Delete` 删除、完整 `Ctrl+Z` / `Ctrl+Y` 撤销重做。

### 3. 悬浮贴图引擎（Paste / Pin）
- **智能剪贴板识别 (`F3`)**：支持 PNG（保留透明通道）与 CF_DIB 图片、复制的图片文件、**GIF 动图自动播放**、**纯文本自动渲染为悬浮便签卡片**、**色值文本（`#RGB` / `#RRGGBB` / `rgb(...)`）自动渲染为色卡**。
- **截屏原地直贴 (`Ctrl+T` / `F3`)**：带柔和 Alpha 投影（`UpdateLayeredWindow`）。
- **丝滑交互**：滚轮围绕光标 10%–1000% 缩放（超 200% 自动切换像素近邻清晰网格）、`Ctrl+滚轮` 调透明度、`1/2/3/4/0` 旋转/翻转/重置、`Shift+双击` 缩略图模式、`X`/`F4` 鼠标穿透、`Space` **在贴图上直接二次标注**、`Alt` 悬停实时取色、边缘吸附与贴图分组管理。

### 4. 内置轻量离线 OCR（图片转文字）
- **多入口触发**：`F1` 截屏下方工具栏点击 **「文」**（或按 `O`）、冻结选区右键 **「图片转文字」**、或对着悬浮贴图右键 **「图片转文字」**。
- **独立置顶弹窗（左图右文）**：左侧原图支持自适应 / 100% / `+` `-` 缩放对照，右侧实时编辑识别文字，支持一键复制、**转为悬浮文字贴图**与导出文本。
- **高准确度防乱码内核**：`Gray8` 灰度化消除 ClearType 彩边 + 暗黑模式自动反色 + 对比度拉伸与锐化 + **双尺度一致性置信度检验**，提供 **严格（默认）/ 标准 / 宽松** 三档实时过滤。
- **9 种排版与自由清洗组合**：原始换行、智能分段、单行紧凑、单行空格、自定义分隔符、Markdown 列表、编号列表、Excel TSV、JSON 数组 + 去重 / 去中文间空格 / 转半角标点 / 关键词筛选。

### 5. 截图历史记录（持久化最近 20 张）
- 每次截屏完成自动归档到本地 `history/` 目录（只读目录自动回退 `%APPDATA%\OpenSnipaste\history\`），默认保留最近 **20 张**（可在设置调 5–50 张），重启不丢失。
- 设置内 **「📜 历史记录」** 页（及托盘菜单直达）以缩略图列表展示，每张支持一键 **复制 / 贴到屏幕 / 图片转文字 / 另存为 / 删除**。

### 6. 全局快捷键强制覆盖与冲突查看面板
- 独立零阻塞线程运行 `WH_KEYBOARD_LL` 底层键盘钩子，优先拦截并覆盖其他程序（如原版 Snipaste、微信、QQ、浏览器 F1 帮助页等）的热键占用。
- `egui` 内置 **快捷键与冲突检测面板**：自动识别系统冲突与运行中的疑似占用进程，并支持 **「🎯 实测定位」** 精准抓出未知冲突程序的真实进程名、PID 与 `.exe` 路径。

---

## 默认快捷键速查

| 功能 | 默认快捷键 |
| :--- | :--- |
| 开始截屏 / 截屏并直接复制 | `F1` / `Shift + F1` |
| 延时截屏 / 重复上次截屏 | `Ctrl + F1` / `Ctrl + Shift + F1` |
| 贴图（剪贴板内容） / 隐藏显示所有贴图 | `F3` / `Shift + F3` |
| 切换全局贴图鼠标穿透 | `F4` |
| 截屏时图片转文字 (OCR) / 贴到屏幕 | `O` / `Ctrl + T` 或 `F3` |
| 截屏时另存为 / 快速保存 | `Ctrl + S` / `Ctrl + Shift + S` |
| 截屏历史回溯 | `,` / `.` |
| 贴图缩放 / 不透明度 | `滚轮` / `Ctrl + 滚轮` |
| 贴图旋转 / 翻转 / 重置 | `1` / `2` / `3` / `4` / `0` |
| 贴图缩略图 / 二次标注 / 鼠标穿透 / OCR | `Shift + 双击` / `Space` / `X` / `O` |

---

## 下载与使用

直接前往 [Releases](https://github.com/beichenghan/opensnipaste/releases) 下载最新单文件 **`opensnipaste.exe`**，双击即可运行（无需安装任何运行环境）。

## 从源码编译

### 环境要求
- Windows 10 / 11 (x64)
- Rust 工具链（`stable-x86_64-pc-windows-msvc`）与 Visual Studio C++ Build Tools

### 构建命令

```powershell
# 运行单元测试
cargo test

# 一键编译发布版（自动静态链接 CRT，输出至项目根目录 opensnipaste.exe）
.\build_release.ps1
# 或直接双击 build_release.bat
```

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
