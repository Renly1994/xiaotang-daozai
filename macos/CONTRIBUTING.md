# 参与岛仔 Mac 版开发

本文件说明 `macos/` 子目录的开发、测试与打包方式。上游整体贡献规范见根目录 [CONTRIBUTING.md](../CONTRIBUTING.md)。

欢迎在仓库 Issue 中反馈 Mac 版问题或提交 PR（改动路径限定在 `macos/` 下即可，不会影响 Windows 构建）。报告问题时，请附上岛仔版本、macOS 版本、芯片型号和复现步骤。遇到显示问题时，请说明屏幕数量、缩放设置及小岛所在的屏幕。

## 本地开发

在 Mac 上安装 Xcode 命令行工具和 Rust stable（构建通用包还需 `rustup target add x86_64-apple-darwin`）。进入 `macos/` 目录后，为开发实例指定临时数据目录，避免覆盖日常使用的数据：

```sh
cd macos
export DAOZAI_DATA_DIR="$(mktemp -d)"
cargo test --locked --lib --bin daozai --tests -- --test-threads=4
cargo run --locked --bin daozai
```

常规测试使用合成数据。需要真实账号或导出截图的测试请单独在本机运行，不要在公共 CI 中连接私人账号。

Node 脚本测试：

```sh
node --test tests/*.test.mjs
```

需要验证安装包时，运行 `bash scripts/package-macos.sh`，然后在 `macos/dist/` 下查看生成的通用 DMG。

实际启动冒烟测试：

```sh
cargo build --locked --bin daozai
bash scripts/smoke-macos.sh
```

冒烟脚本中的「鼠标悬停展开」检查需要终端具备 macOS「辅助功能」权限；未授权时脚本会自动跳过该项并明确提示，不会误报失败。

## 打包与签名说明

`scripts/package-macos.sh` 默认使用临时签名（ad hoc），生成本地测试用 DMG。发布者如需跨版本复用自签名身份，可显式设置 `DAOZAI_SIGNING_IDENTITY=local`，脚本会在 `~/Library/Application Support/Daozai Release Signing/` 下生成并复用本地证书（切勿把私钥或证书提交到仓库）。

应用内更新会校验安装包的 SHA-256、Ed25519 签名（对应公钥 `assets/macos-update.pub`）、Bundle ID 和版本号：

1. 只有 Release 正文中带有匹配的 `<!-- daozai-ed25519 ... -->` 签名注释时，「更新并重启」按钮才可用；否则提供手动下载链接。
2. 更新源默认是 `Cargo.toml` 中 `repository` 指向的 GitHub Releases（当前为 `https://github.com/Renly1994/xiaotang-daozai`）。
3. 如果分发方需要自建镜像回退源，可在**编译打包时**设置 `DAOZAI_UPDATE_MIRROR`（例如 `https://example.com/mirror`）。默认未设置时不会访问任何第三方镜像服务器。若使用 `http://` 镜像，打包脚本只会为该镜像域名写入最小的 ATS 例外。

## 代码导航

| 目录或文件（均相对 `macos/`） | 内容 |
| --- | --- |
| `src/main.rs`、`src/macos_shell.rs`、`src/macos/` | 应用入口、原生窗口与系统交互（AppKit / objc2） |
| `src/app.rs`、`src/pages.rs` | 应用状态与主界面 |
| `src/performance/macos.rs`、`src/performance/process.rs` | macOS 系统性能采集、进程列表与结束进程 |
| `src/bt/macos.rs` | macOS 蓝牙设备与电量读取 |
| `src/updates.rs`、`src/updates/install.rs` | 版本检查、SHA-256 / Ed25519 校验与原地更新 |
| `src/ui_tests.rs` | 界面交互与布局回归测试 |
| `scripts/package-macos.sh`、`scripts/sign-macos.sh`、`scripts/smoke-macos.sh` | 打包、签名与冒烟脚本 |

## 提交要求

修复问题时请提供能复现的测试，界面变更请附上已遮挡私人信息的截图。不要提交个人配置、授权码、Cookie、编译产物或真实账号数据。

源码贡献按仓库的 [MIT License](LICENSE) 提交；第三方素材须注明来源和许可，保留第三方依赖的原始版权声明。
