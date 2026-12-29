# rust-mssh

轻量、免安装的纯 Rust 多屏 SSH 终端工具，专为 **Windows Server** 及受限内网环境打造——单文件 `.exe`，零 WebView2 / WSL 依赖，双击即用。

## 已实现功能 (MVP v0.1)

- **主机分组管理**：支持分组展示、搜索、密码与私钥认证、便携模式配置持久化（Windows 下自动优先读写 `.exe` 同目录 `rust-mssh-config.json`）。
- **多级跳板机**：支持任意级跳板机链（`A → B → C → 目标机`），内置循环引用检测与 SSH KeepAlive 防断线。
- **一键任意 N 宫格多屏**：左侧勾选任意数量主机（4 / 6 / 9 / 12 / 16+ 台）或保存为快捷预设，点击「一键多屏」自动平铺全屏，无需手动拖拽。
- **多屏同步输入与安全防呆**：
  - 一键切换单屏 / 同步输入模式，支持单独勾选/排除特定分屏参与同步。
  - 同步模式全屏红框与红色状态栏强提醒。
  - 内置高危命令拦截（`rm -rf`、`reboot`、`shutdown` 等）与多行粘贴二次确认。
  - 支持任意分屏临时全屏放大与还原。

## 下一阶段计划 (v0.2)

- SFTP 远程目录浏览、文件上传与下载（自动复用多级跳板机连接）
- 覆盖写入确认与原子临时文件上传保护
- 凭据加密与 `known_hosts` 指纹校验

## Windows 单文件打包 (GitHub Actions)

本仓库已内置 [`.github/workflows/build-windows.yml`](.github/workflows/build-windows.yml)：
- 每次推送到 `main` 分支，GitHub Actions 会自动在 `windows-latest` 上执行单元测试并打包 `rust-mssh-windows-x86_64.exe`（可在 Actions 页面的 Artifacts 直接下载）。
- 推送 `v*` 标签（如 `git tag v0.1.0 && git push origin v0.1.0`）会自动创建 GitHub Release 并附带 `.exe` 安装包。

## 本地开发与测试

```bash
cargo test
cargo run
```
