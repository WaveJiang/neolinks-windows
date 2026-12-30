# NeoLinks Windows 发布维护指南

## 两种签名

- **Windows Authenticode**：由受信任的代码签名证书验证 EXE 的发布者和完整性。需要提前申请证书；当前公开的预览版未做 Windows 代码签名。即使签名也不能保证 SmartScreen 立刻不提示。
- **更新签名**：独立的 ECDSA P-256 密钥。客户端固定公钥，对官方更新清单验真，再按文件大小、SHA-256 与 Windows 签名状态校验安装器。不能代替 Authenticode 或消除 Windows 的提示。

## Authenticode 构建

在 Windows 安装官方 SDK（包含 [SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)）、NSIS 和 Rust 工具链。取得受信任证书后，在当前用户 `My` 证书存储中通过证书提供商连接签名密钥，不要将私钥或 PIN 放入 Git。

```powershell
pwsh -NoProfile -File .\build-installer.ps1 -Sign -CertificateThumbprint '<证书指纹>' -SignTool '<Windows SDK 签名工具完整路径>' -MakeNSIS '<makensis.exe 完整路径>'
```

签名模式会先验证工具及证书，重新构建发布版，对主程序、卸载程序和安装器分别执行 SHA-256 签名、可信时间戳与验签；失败停止，不产出新的签名发布文件。签名安装包、便携 ZIP 与 SHA-256 文件位于 `outputs/signed/`。无需证书的开发构建仍可按 README 使用，但不应将它误认为已签名的发布包。

证书渠道：可先评估 [SignPath Foundation](https://signpath.org/) 的开源项目免费签名（需满足其[条件](https://signpath.org/terms)，包括公开、维护、可靠自动构建及人工批准等；审核通过前并非已具备资格），或参考[微软代码签名选项](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/code-signing-options)选择支持维护者身份及地区的商业证书/服务。SignPath 等云签名需要另行按其批准的构建与签名流程接入，不能直接用上面的本机证书参数代替。

## 更新密钥管理（维护者）

正式公钥已固定在 `assets/update-public-key.hex`。只提交公钥，私钥通过 Windows DPAPI 当前账户加密保存于仓库外的 `%LOCALAPPDATA%\NeoLinksDev\Signing\windows-update-v1.dpapi`。不要重新执行 Init 或替换已有密钥；密钥丢失时必须从原密钥的加密备份恢复，否则旧客户端无法验证签名。

请在维护者控制的外部目录生成加密备份，按交互提示设置并另行安全保管强密码：

```powershell
pwsh -NoProfile -File .\tools\update-key.ps1 -Action Backup -BackupFile 'E:\offline-backup\neolinks-update.pk8'
```

在更换电脑后，先检出相同的公开公钥，再使用该加密备份执行 `-Action Restore -BackupFile <备份文件>`，脚本会校验公钥并拒绝覆盖现有私钥。不要上传备份文件或口令。普通贡献者无需持有发布密钥即可构建和测试。

## 自动构建验证与本机打包

[Windows build and verification](https://github.com/WaveJiang/neolinks-windows/actions/workflows/windows-build.yml) 由维护者在 GitHub Actions 页面手动触发（`workflow_dispatch`）时，检查 `cargo fmt`、`cargo clippy --all-targets -- -D warnings`，并从公开源码构建、测试、短期保存未签名的测试产物（日常推送与 Pull Request 不自动触发构建）。工具链版本由根目录 `rust-toolchain.toml` 固定（当前 1.101.0，CI 同步安装该版本）。GitHub Actions 不向 Releases 发布，不接触签名密钥。

实际发布包在维护者的 Windows 开发电脑完成：先 `pwsh -NoProfile -File .\build.ps1`，再 `pwsh -NoProfile -File .\build-installer.ps1 -MakeNSIS <已验证的 makensis.exe 路径>`。打包同时生成安装程序、便携 ZIP 及对应 SHA-256 文件；两种产物使用同一份经过测试的 EXE。避免依赖 CI 临时从第三方站点下载打包器，证书申请目前暂停。

## 发布顺序（每次实际发版须得到维护者批准）

1. 修改 `Cargo.toml` 的数字版本号并同步锁文件；从已审查的提交构建，测试并生成新的安装器和便携包。
2. 优先使用可信 Windows 签名；检查安装、覆盖安装、卸载、散列和签名结果。明确标注未签名预览版，不要覆盖或替换已发布同版本安装器。
3. 上传新版本至 GitHub Releases，回下载核对文件与本地 SHA-256，且安装器文件名必须是 `NeoLinks-Windows-Setup-x64-<版本>.exe`。
4. 使用正式更新密钥，针对**下载得到的那份**安装器生成清单。默认要求可信 Authenticode 和时间戳；只有明确批准的未签名预览版才添加 `-AllowUnsigned`。

```powershell
pwsh -NoProfile -File .\tools\update-key.ps1 -Action Manifest -Installer '<已核对的安装器完整路径>'
```

5. 检查 `outputs/windows-x64.txt` 中的版本、长度、SHA-256、签名政策；将其复制至 `docs/windows-x64.txt`，连同官网最新下载链接提交并推送，然后等待 Pages 构建。
6. 在旧版客户端自动或手动检查更新并确认新版本信息，验证真实下载和校验后取消，最后在测试环境完成安装；不对真实用户进行静默安装。已经使用可信签名的客户端拒绝降级到未签名预览版。

客户端下载地址固定为 GitHub 项目的 Releases 路径，不接受清单提供的任意 URL；仅接受规定的 GitHub HTTPS 资源跳转。自动测试中的公开网络用例默认忽略，发版维护者可在配置好工具链后用 `cargo test --locked update:: -- --ignored` 进行真实只读下载验证，不会运行安装器。更换更新公钥属于独立迁移项目，不能直接覆盖旧公钥。
