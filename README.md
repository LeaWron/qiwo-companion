# qiwo-companion

齐我输入法的桌面伴随应用（Tauri，Windows/macOS/Linux 一份代码），
承载现代设置界面：WebDAV 同步、方案/词库管理、安装引导、更新检查。
以 crate 方式直接链接 `qiwo-sync-core`（子模块），与各端共用同一套
同步协议与配置文件（`<Rime 用户目录>/.qiwo-sync/webdav.ini`）。

## 当前状态（骨架）

- ✅ WebDAV 同步配置页 + 手动 同步/推送/拉取（qiwo-sync 引擎直连）
- ⬜ 触发前端重新部署（各端 IPC）
- ⬜ 方案/词库管理（消费 qiwo-rime-data）
- ⬜ 更新检查（qiwo-releases API）
- ⬜ 托盘常驻与自动同步

## 构建

需要 Rust 1.88+ 与平台 WebView（Windows 自带 WebView2）：

```sh
cargo tauri dev   # 或 cd src-tauri && cargo run
```

前端为纯静态页面（`dist/`），无 Node 依赖。
