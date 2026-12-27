# MyCodex 认证后台构建与校验

[MyCodex Auth Host](https://github.com/accessaicode/MyCodex-auth-host) 基于 [CC Switch](https://github.com/farion1231/cc-switch)。运行环境见[运行说明](mycodex-auth-runtime.md)。

## 本地检查

在仓库根目录运行 `python -B scripts/Test-MyCodexAuthRelease.py`，离线检查四个平台的包结构、版本、源码提交和 SHA-256。该检查使用模拟文件。原生进程测试见 `src-tauri/tests/mycodex_host_core.rs` 和 `src-tauri/tests/mycodex_gui.rs`。

调整后台版本时，同步更新 `src-tauri/src/mycodex_host/identity.rs`、`scripts/Package-MyCodexAuthCore.ps1`、`scripts/Package-MyCodexAuthCore.py`、`scripts/Release-MyCodexAuthCore.py` 和对应测试。后台版本与 CC Switch 桌面版各自维护。

## 构建与验证

[Authentication core](../.github/workflows/auth-core-release.yml) 由维护者手动启动，覆盖 Windows x64、Linux x64、Linux ARM64 和 macOS Apple Silicon。选择分支只生成测试产物。正式发布需单独授权，使用指向公开源码提交的新标签 `auth-core-vX.Y.Z`，已发布的标签和附件保持不变。

每次发布包含四个安装包、四份平台清单、`release-manifest.json` 和 `SHA256SUMS.txt`。包内保留 `LICENSE`、`RUNTIME.md` 和 `dependencies.txt`。同步到分发站点时，须核对公开标签指向的提交和全部附件。

[Windows 客户端](https://github.com/accessaicode/MyCodex) 独立固定后台版本。更新前核对清单里的 `sourceRevision`、压缩包 `asset.sha256` 和可执行文件 `asset.manifest.sha256`。评估旧版兼容性时须检查协议、数据库版本和能力声明，并验证直连与转换路由。
