# NeoLinks Windows

[Windows 官网](https://wavejiang.github.io/neolinks-windows/) · [下载 Windows x64 安装包](https://github.com/WaveJiang/neolinks-windows/releases/download/v0.1.0/NeoLinks-Windows-Setup-x64-0.1.0.exe) · [Android 版](https://neolinks.top/#download)

NeoLinks Windows 是一款用 Rust 和 Win32 编写的本地看图工具。拖入图片或文件夹即可浏览，支持缩略图胶片栏、EXIF 信息、GIF 动画和实况照片播放。旋转和缩放只改变当前视图，程序不会修改原图或注册默认文件关联。

![NeoLinks 在深色窗口中浏览海岸照片，底部展开缩略图胶片栏](docs/viewer.webp)

## 快速开始

下载 Windows x64 安装包，双击运行，安装完成后从开始菜单打开 **NeoLinks Windows**。程序安装到当前用户的 `%LOCALAPPDATA%\Programs\NeoLinks Windows`，无需管理员权限。可从 Windows 设置的应用列表卸载，个人偏好会保留。

需要免安装时，可以在 [Releases](https://github.com/WaveJiang/neolinks-windows/releases/tag/v0.1.0) 下载 ZIP，解压后运行 `NeoLinks.exe`。两种版本的看图程序相同。预览版未签名，可用 `Get-FileHash -Algorithm SHA256` 对照发布页提供的校验值。

手机上想整理相册、编辑照片或添加水印，可以[下载 NeoLinks 安卓版](https://neolinks.top/#download)。Windows 欢迎页和标题栏右键菜单也提供该链接，点击后通过默认浏览器打开下载页。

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

[安装脚本](installer/NeoLinks.nsi) 将当前 Release 目录中的程序和许可文件打包，输出安装程序和 SHA-256 校验文件到 `outputs/`。安装程序包含[NSIS 许可说明](installer/THIRD_PARTY_NOTICES.txt)。

## 应用内更新（开发版）

后续包含更新功能的版本可右击标题栏，选择「检查更新…」。仅在用户主动检查时连接官方更新服务；检查不会上传照片、文件名或路径。发现新版本后需先确认下载，安装包通过发布者签名清单、SHA-256 和 Windows 签名状态校验后，还需再次确认才会关闭查看器并启动安装向导。便携版会安装一份独立的当前用户版本，不会替换便携副本。

已发布的 v0.1.0 尚未包含此功能；需要手动安装未来提供更新功能的首个版本。签名构建、更新清单、密钥备份及发布顺序见[发布维护指南](guide/RELEASE.md)。

## 看图

| 操作 | 快捷键 |
| --- | --- |
| 打开图片，可多选 | Ctrl + O |
| 打开文件夹 | Ctrl + Shift + O |
| 切换图片 | ← 或 → |
| 缩放、适应窗口、实际大小 | 滚轮、0、1 |
| 胶片栏、排序、图片信息 | G、S、I |
| 播放实况、实况静音、暂停或继续 GIF | L、M、P |
| 旋转、明暗主题、全屏 | R、T、F11 |

程序通过 Windows Imaging Component 解码图片，通过 Media Foundation 播放实况。WebP、HEIC、AVIF、HEVC 的支持取决于本机解码器。实况可来自照片内嵌的视频，也可来自同目录下同名的 MOV 文件。配对仅按文件名匹配，可能选中无关视频。

窗口位置、主题、最近打开的目录等偏好保存在 `%LOCALAPPDATA%\NeoLinks\WindowsViewer`。更多操作、格式限制和代码入口见[使用说明](guide/VIEWER.md)。

## 开发

- [src/main.rs](src/main.rs) 负责窗口和消息处理。[Cargo.lock](Cargo.lock) 固定依赖版本。
- 界面按 Windows 显示语言切换中文或英文。修改 [tools/batches.py](tools/batches.py) 中的 `WINDOWS_BATCHES`，按中文、资源键、英文的顺序维护每条文案。[resources.py](resources.py) 在构建时检查并生成资源。
- [测试素材](tests/fixtures/README.md) 包含合成的 JPEG 和带音轨的 MP4，供解码、方向、缩略图和实况测试使用。
- [docs/](docs/) 是 GitHub Pages 的静态站点目录。界面截图使用 NeoLinks 为官网生成的演示照片。

## 许可

Windows 版源码采用 [MIT](LICENSE) 许可。图标、字标及名称的使用见[品牌说明](BRAND.md)。随包附带[第三方许可](THIRD_PARTY_NOTICES.txt)。
