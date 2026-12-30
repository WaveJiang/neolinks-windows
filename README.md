<p align="center"><img src="assets/neolinks-icon.png" alt="NeoLinks" width="76"></p>

# NeoLinks

**轻量、简洁的原生 Windows 看图工具。**

浏览本地照片、GIF 和实况照片，快速查看拍摄信息。无需注册账号，照片始终保存在本机。

本仓库是 **Windows 独立开源项目（MIT）**；Android 版本独立维护，暂未开源。

[**下载安装包（Windows x64）**](https://github.com/WaveJiang/neolinks-windows/releases/download/v0.1.1/NeoLinks-Windows-Setup-x64-0.1.1.exe) · [所有版本 Releases](https://github.com/WaveJiang/neolinks-windows/releases) · [Windows 官网](https://wavejiang.github.io/neolinks-windows/)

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

两种版本拥有相同的看图功能，无需管理员权限。不修改默认图片关联，卸载不会删除照片或个人偏好。当前公开 v0.1.1 为未签名预览版，Windows 可能显示未知发布者提醒。

## 主要功能

- **看图与导航**：拖入图片、文件夹或多选文件；快速翻页、排序、胶片栏。
- **查看体验**：跟随鼠标平滑缩放、双击放大/恢复、拖拽、旋转、全屏和明暗主题。鼠标移动时显示工具栏，停留后自动隐藏。
- **实况与动图**：GIF 播放、实况照片及同名视频配对，支持静音。
- **图片信息**：查看 EXIF、尺寸、拍摄参数与文件信息。
- **本地优先**：查看、缩放和旋转不会修改原图；HEIC、HEVC、AVIF 等格式视本机解码器而定。

更多操作与快捷键见 [使用指南](guide/VIEWER.md)。

## 应用内更新

从 v0.1.1 开始，NeoLinks在启动时后台检查更新（成功检查后至少间隔一小时），只在发现可信新版本时提示，不自动下载安装。也可以右击标题栏选择「检查更新…」，或从「关于 NeoLinks」进入。

下载与启动安装分别需要用户确认；更新清单经发布者公钥验签并核对安装包 SHA-256。已公开的 v0.1.0 尚不含该功能，首次升级需要手动安装 v0.1.1，之后可使用应用内更新。详见 [发布维护指南](guide/RELEASE.md)。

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

源码入口：[src/main.rs](src/main.rs) · [本地化文案](tools/batches.py) · [测试素材](tests/fixtures/README.md) · [发布维护指南](guide/RELEASE.md)

## 许可

Windows 版源码采用 [MIT](LICENSE) 许可。图标、字标及名称的使用见[品牌说明](BRAND.md)。随包附带[第三方许可](THIRD_PARTY_NOTICES.txt)。
