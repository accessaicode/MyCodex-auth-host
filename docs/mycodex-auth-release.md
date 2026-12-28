# MyCodex 认证后台构建与校验

[MyCodex Auth Host](https://github.com/accessaicode/MyCodex-auth-host) 基于 [CC Switch](https://github.com/farion1231/cc-switch)。运行环境见[运行说明](mycodex-auth-runtime.md)。

## 本地检查

在仓库根目录运行 `python -B scripts/Test-MyCodexAuthRelease.py`，离线检查四个平台的包结构、版本、源码提交和 SHA-256。该检查使用模拟文件。原生进程测试见 `src-tauri/tests/mycodex_host_core.rs` 和 `src-tauri/tests/mycodex_gui.rs`。

调整后台版本时，同步更新 `src-tauri/src/mycodex_host/identity.rs`、`scripts/Package-MyCodexAuthCore.ps1`、`scripts/Package-MyCodexAuthCore.py`、`scripts/Release-MyCodexAuthCore.py` 和对应测试。后台版本与 CC Switch 桌面版各自维护。

## 构建与验证

[Authentication core](../.github/workflows/auth-core-release.yml) 由维护者手动启动，覆盖 Windows x64、Linux x64、Linux ARM64 和 macOS Apple Silicon。选择分支只生成测试产物。正式发布需单独授权，使用指向公开源码提交的新标签 `auth-core-vX.Y.Z`，已发布的标签和附件保持不变。

每次发布包含四个安装包、四份平台清单、`release-manifest.json` 和 `SHA256SUMS.txt`。包内保留 `LICENSE`、`RUNTIME.md` 和 `dependencies.txt`。同步到分发站点时，须核对公开标签指向的提交和全部附件。

[Windows 客户端](https://github.com/accessaicode/MyCodex) 独立固定后台版本。更新前核对清单里的 `sourceRevision`、压缩包 `asset.sha256` 和可执行文件 `asset.manifest.sha256`。评估旧版兼容性时须检查协议、数据库版本和能力声明，并验证直连与转换路由。

## 手动同步到 GitCode

[同步工具](../scripts/mirror_release.py)从 GitHub 已公开的 Release 下载附件，校验后将相同的文件上传到 [GitCode 分发仓库](https://gitcode.com/gcw_SpGZ48lW/mycodex-auth-host)。只需检出当前仓库。构建、推送源码和发布 GitHub Release 都不会自动触发同步。

在仓库根目录运行以下命令，只检查来源，不上传，也无需 GitCode 令牌。

```powershell
.\publish-gitcode.bat --check-source
.\publish-gitcode.bat auth-core-v0.6.2 --check-source
```

省略标签时，工具从所有公开的 `auth-core-vX.Y.Z` 稳定版中按数字选择最高版本，排除草稿和预发布版。发布工作流使用 `--latest=false`，GitHub 的 Latest 标记可能仍指向较早版本。

获得发布授权后，在同步进程的环境中设置 `GITCODE_TOKEN`。不要把令牌写进脚本、命令参数、日志或附件。Windows 维护者可双击 [publish-gitcode.bat](../publish-gitcode.bat) 同步最高稳定版，需要在 PATH 中安装 Python 3。要同步指定版本，请运行 `.\publish-gitcode.bat auth-core-vX.Y.Z`，将版本号换成已核对的标签。

其他系统可运行 `python3 -B scripts/mirror_release.py`，支持同样的标签和 `--check-source` 参数。如果需要通过 GitHub CLI 取件，可运行 `python -B scripts/Mirror-MyCodexAuthRelease.py auth-core-v0.6.2 --check-source`，该入口要求指定标签。

工具检查标签指向的源码提交、全部 10 个文件、包内清单和 SHA-256。上传后会从公开地址下载复核，已有相同附件会跳过，同名附件内容不同则停止。GitCode 自动生成的源码归档只包含分发仓库的文件，认证后台源码以 GitHub 对应标签为准。
