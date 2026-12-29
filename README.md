# rust-mssh

轻量、免安装的纯 Rust 多屏 SSH 终端工具，专为 **Windows Server / 受限内网环境** 及 **macOS** 打造——纯 CPU 软件渲染（零 GPU / DX12 / OpenGL / WebView2 / WSL 依赖），双击即用。

## 核心功能

- **主机分组管理 & 批量导入**：支持分组展示、搜索、密码/私钥认证、**Excel (`.xlsx`) 模板导出与一键批量导入**（原生支持含英文逗号密码及跳板机按名称自动关联）。
- **AES-256-GCM 凭据加密**：配置文件中所有密码和私钥口令均以随机 Nonce + AES-256-GCM 密文存储，主密钥与 JSON 配置文件分离。
- **多级跳板机**：支持任意级跳板机链（`A -> B -> C -> 目标机`），内置循环检测与 KeepAlive 防断线。
- **标签页 & 一屏多窗口切换**：默认顶部标签页（支持 `Ctrl+Tab` 切换、右键关闭当前/左侧/右侧/其他/所有），顶部滑块一键切换「一屏多窗口」自动平铺任意数量终端。
- **多屏同步输入与安全防呆**：滑块开关 `多屏同步输入: ON/OFF`，开启时全屏红框强提醒，支持单屏勾选排除、高危命令拦截（`rm -rf` / `reboot` / `shutdown` 等）与多行粘贴二次确认。
- **类 Xftp 可视化 SFTP 文件传输**：复用多级跳板机连接，支持远程目录浏览、多文件上传、下载、新建目录、删除、实时进度条与同名覆盖确认。
- **主流终端交互 & 自定义快捷键**：支持跨屏多行滚动选中复制、选中即自动复制、右键菜单或智能复制粘贴、自定义快捷键配置。

## macOS 首次打开提示「已损坏」说明

由于开源版本未购买苹果开发者公证证书，从浏览器或微信下载后 macOS 会附加隔离属性。在终端执行一行命令放行即可正常打开：

```bash
xattr -cr /Applications/rust-mssh.app
```

## 自动构建与发布 (GitHub Actions)

本仓库内置 [`.github/workflows/build-windows.yml`](.github/workflows/build-windows.yml)：
- 推送到 `main` 分支自动产出 `rust-mssh-windows-x86_64.exe` 和 `rust-mssh-macos-arm64.zip` 两个 Artifact。
- 推送 `v*` 标签（如 `git tag v0.2.0 && git push origin v0.2.0`）自动发布双平台 GitHub Release。

## 本地开发与测试

```bash
cargo test
cargo run
```
