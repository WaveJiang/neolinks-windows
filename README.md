<p align="center"><img src="assets/neolinks-icon.png" alt="NeoLinks" width="76"></p>

# NeoLinks

**轻量、简洁的原生 Windows 看图工具。**

浏览本地照片、GIF 和实况照片，快速查看拍摄信息。无需注册账号，照片始终保存在本机。

本仓库是 **Windows 独立开源项目（MIT）**；Android 版本独立维护，暂未开源。

[**下载安装包（Windows x64）**](https://github.com/WaveJiang/neolinks-windows/releases/download/v0.1.2/NeoLinks-Windows-Setup-x64-0.1.2.exe) · [所有版本 Releases](https://github.com/WaveJiang/neolinks-windows/releases) · [Windows 官网](https://wavejiang.github.io/neolinks-windows/)

![NeoLinks 正在浏览本地照片，底部展开胶片栏](docs/readme-viewer.webp)

> 截图展示 v0.1.1 预览版。实际发布功能以 Release 说明为准。

## 关于这个项目

Windows 版是一套独立的原生应用，可以单独构建、安装和使用，不依赖 Android 版或云服务。

| 版本 | 定位 | 源码 |
| --- | --- | --- |
| Windows | 本地看图、图片信息、实况照片 | 本仓库，MIT 开源 |
| Android | 手机图库、影像编辑与创作 | 独立维护，暂未开源；[Android 官网](https://neolinks.top/) |

两个版本有各自的功能与发布节奏。Windows 版的开源许可不涵盖 Android 版源码、服务或其他独立产品。

## 下载与安装

访问 [Releases](https://github.com/WaveJiang/neolinks-windows/releases)，打开所需版本，展开页面底部 **Assets**：

| 文件 | 用途 |
| --- | --- |
| `NeoLinks-Windows-Setup-x64-*.exe` | **推荐**：双击安装，从开始菜单启动，在系统设置中卸载 |
| `NeoLinks-Windows-x64-*.zip` | 便携版：解压后运行 `NeoLinks.exe` |
| `*.sha256` | 对照下载文件的 SHA-256 校验值 |

两种版本拥有相同的看图功能，无需管理员权限。不修改系统默认图片关联（绝不改动 Windows `UserChoice`），卸载不会删除照片或个人偏好。安装包会为当前用户（HKCU）写入「打开方式」候选项；便携版可在应用内「设置 → 打开方式 / 默认应用」按需注册或取消。当前公开 v0.1.2 为未签名预览版，Windows 可能显示未知发布者提醒。安装或应用内更新前会礼貌请求正在运行的看图窗口退出（`WM_CLOSE`，不强杀进程）。

## 主要功能

- **看图与导航**：拖入图片、文件夹或多选文件；快速翻页、胶片栏、排序与排序方式记忆、实时目录监听（新增/删除/重命名文件自动刷新列表）、浏览历史（`Alt+←/→` 或鼠标侧键前进/后退）与幻灯片播放（`F5`）。
- **查看体验**：跟随鼠标平滑缩放、双击放大/恢复、拖拽、旋转、全屏和明暗主题（跟随系统/浅色/深色）；支持触控板双指缩放与平移。鼠标移动时显示工具栏，停留后自动隐藏。
- **文件管理**：按 `Delete` 确认后将当前图片移入 Windows 回收站（可还原，绝不永久删除）；按 `F2` 通过系统对话框重命名（自动保留扩展名、拒绝非法字符/保留名/重名冲突，不覆盖已有文件）。
- **格式、色彩与性能**：ICC 色彩配置文件自动转换到 sRGB；大幅静态图使用 mip 金字塔加速缩小采样，超长边（>4096 像素）图片先显示约 2048 像素渐进预览再无缝替换全分辨率。除常见格式外，RAW（DNG/CR2/CR3/NEF/ARW 等）与 JPEG XL（JXL）在本机安装对应 WIC 解码器（如微软 RAW Image Extension）后即可浏览，缺少解码器时会给出明确分类提示而非笼统报错。
- **实况与动图**：GIF 播放、实况照片（内嵌视频轨或同名 MOV）配对与静音播放。配对采用防误配保护：双方含 Apple 内容标识时必须完全一致，否则结合文件修改时间容差与画面长宽比校验，避免误配无关同名视频。
- **图片信息与地图**：查看 EXIF、尺寸、拍摄参数、文件信息及 GPS 位置。无后台联网与反向地理编码；仅在用户显式点击/键盘激活「在地图中打开」时，用默认浏览器打开 OpenStreetMap 对应坐标。
- **偏好与单窗口**：主题、静音、信息栏宽度、排序、窗口位置与最近目录统一原子写入 `%LOCALAPPDATA%\NeoLinks\WindowsViewer\settings.cfg`（旧版 `.txt` 偏好只读回退、原样保留）。可选开启「单窗口模式」：再次带路径启动时将文件转发给已运行窗口并激活前台。
- **无障碍**：支持 Tab / Shift+Tab 键盘焦点环、Enter/Space 激活按钮、高对比度系统配色与减少动态效果（关闭动画过渡）；实现 Windows UI Automation（UIA）根窗口与可见按钮 Provider，支持 Name/ControlType/焦点/Invoke 模式，便于屏幕阅读器与辅助工具识别和操作。
- **本地优先**：查看、缩放和旋转不会修改原图；HEIC、HEVC、AVIF 等格式视本机解码器而定。

更多操作与快捷键见 [使用指南](guide/VIEWER.md)。

## 应用内更新

从 v0.1.1 开始，NeoLinks在启动时后台检查更新（成功检查后至少间隔一小时），只在发现可信新版本时提示，不自动下载安装。也可以右击标题栏选择「检查更新…」，或从「关于 NeoLinks」进入。

下载与启动安装分别需要用户确认；更新清单经发布者公钥验签并核对安装包 SHA-256。安装器启动前会请求正在运行的看图窗口正常退出（最多等待约 3 秒，未退出则提示重试或取消，绝不强制结束进程），失败或中断遗留超过 24 小时的更新暂存目录会在后台静默清理。已公开的 v0.1.0 尚不含该功能，需先手动安装 v0.1.1 或更新版本；从 v0.1.1 起可在应用内直接升级到 v0.1.2 及后续版本。详见 [发布维护指南](guide/RELEASE.md)。

## 开发与贡献

采用 Rust、Win32、Direct2D、WIC 与 Media Foundation。Windows x64 工程、安装器、使用指南与官网均在本仓库维护。欢迎通过 [Issues](https://github.com/WaveJiang/neolinks-windows/issues) 提交问题、复现步骤或功能建议。

<details>
<summary>展开：本地构建与安装包</summary>

## 构建与运行

在 Windows x64 上准备 PowerShell 7、Python 3 和 Rust。首次构建时 Cargo 需要下载锁定的依赖。Python 只用标准库。

- 使用 Rust GNU 工具链时，将 LLVM-MinGW 的 `bin` 目录加入 `PATH`，确保可以运行 `x86_64-w64-mingw32-clang.exe`、`dlltool.exe` 和 `windres.exe`。
- 使用 Rust MSVC 工具链时，在已加载 Visual Studio C++ 工具和 Windows SDK 的开发者终端中运行，确保 `link.exe` 和 `rc.exe` 可用。

在项目根目录运行以下命令。脚本先执行测试，再构建程序并复制第三方许可。重新构建前请先关闭同一输出目录中的程序。

```powershell
pwsh -NoProfile -File .\build.ps1 -DebugBuild
.\outputs\NeoLinks-Windows-Debug\NeoLinks.exe .\tests\fixtures\pattern.jpg
```

省略 `-DebugBuild` 可构建优化版本，输出到 `outputs/NeoLinks-Windows/`。启动程序无需 Rust、Python 或 FFmpeg。构建默认只写入本项目，显式传入 `-UpdateDev` 才会覆盖已有的 `%LOCALAPPDATA%\NeoLinksDev\NeoLinks.exe` 开发副本。

## 生成安装包

先运行不带 `-DebugBuild` 的构建脚本，再使用 [NSIS](https://nsis.sourceforge.io/) 编译安装包。已验证 NSIS 3.13。将 `makensis.exe` 放入 PATH 或通过 `-MakeNSIS` 传入完整路径。

```powershell
pwsh -NoProfile -File .\build.ps1
pwsh -NoProfile -File .\build-installer.ps1
```

[安装脚本](installer/NeoLinks.nsi) 将当前本地 Release 构建目录中的程序和许可文件打包，输出安装程序、便携 ZIP 和对应 SHA-256 校验文件到 `outputs/`。安装程序包含[NSIS 许可说明](installer/THIRD_PARTY_NOTICES.txt)。

</details>

源码入口：[src/main.rs](src/main.rs)（窗口消息路由）· [src/model.rs](src/model.rs)（视图与界面状态模型）· [src/actions.rs](src/actions.rs)（动作、文件操作与输入处理）· [src/timers.rs](src/timers.rs)（定时器调度）· [src/uia.rs](src/uia.rs)（UI Automation Provider）· [本地化文案](tools/batches.py) · [测试素材](tests/fixtures/README.md) · [使用指南](guide/VIEWER.md) · [发布维护指南](guide/RELEASE.md)

## 许可

Windows 版源码采用 [MIT](LICENSE) 许可。图标、字标及名称的使用见[品牌说明](BRAND.md)。随包附带[第三方许可](THIRD_PARTY_NOTICES.txt)。
