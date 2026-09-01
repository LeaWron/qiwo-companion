# qiwo-companion

齐我输入法的桌面伴随应用（Tauri，Windows / macOS / Linux 一份代码），
承载现代设置界面：WebDAV 同步、更新检查与安装。
以 crate 方式直接链接 `qiwo-sync-core`（子模块），与各端共用同一套同步协议。
配置文件不是助手自己定的，而是**跟着各平台输入法本体走**，见下。

## 分发方式

**不单独安装。** 三端的输入法安装包都把助手打包在里面：

| 平台 | 位置 | 装入方 |
|------|------|--------|
| Windows | `<安装目录>\qiwo-companion.exe` | NSIS 安装器 |
| macOS | `Qiwo.app/Contents/Helpers/qiwo-companion.app` | 打包脚本嵌入 |
| Linux | `/usr/libexec/qiwo/qiwo-companion` | tar 包的 `install.sh` |

各端从输入法的托盘/面板菜单「齐我助手」拉起。`companion-v*` 这个发布通道只是
给各端打包时取用裸产物，用户不需要去下载。

因此助手自身没有独立的更新渠道——新版助手随下一次输入法更新一起送达。
「检查更新」会照实报告助手版本，但可点的更新动作永远落在输入法上。

## 功能

- ✅ WebDAV 同步配置页 + 手动 同步/推送/拉取（qiwo-sync 引擎直连）
- ✅ 触发前端重新部署（Windows 调 `QiwoDeployer /deploy`、macOS 调 `Qiwo --reload`、Linux `ibus restart`）
- ✅ 更新检查：同时查助手（`companion-v*`）与本机输入法（`win-v*` / `mac-v*` / `lin-v*`）
- ✅ **Linux 一键更新输入法**：下载 tarball → 解包 → `pkexec` 提权跑 `install.sh` → 重启 ibus，
  全程图形授权，不需要终端
- ⬜ 方案/词库管理（消费 qiwo-rime-data）
- ⬜ 托盘常驻与自动同步（定时同步目前在输入法本体，助手只有手动路径）

一键更新只在 Linux 走助手。Windows / macOS 的输入法本体自带
WinSparkle / Sparkle，托盘那条「检查更新」已经是一键下载安装的，
助手再实现一遍就成了第二套更新器。

### 本机输入法版本从哪读

| 平台 | 来源 |
|------|------|
| Windows | 注册表 `HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\Qiwo` 的 `DisplayVersion`（32 位视图） |
| macOS | `/Library/Input Methods/Qiwo.app/Contents/Info.plist` 的 `CFBundleVersion` |
| Linux | `/usr/share/qiwo/VERSION`（或 `/usr/local` 下同名文件）——Linux 没有注册表或包内元数据的等价物，这个纯文本文件是 qiwo-lin 的 CMake 专门为此装的 |

### 配置存在哪

助手不另立门户，直接读写各平台输入法本体那一份，这样在哪边改都是同一份配置：

| 平台 | 文件 | 密码 |
|------|------|------|
| Windows | `%APPDATA%\Rime\.qiwo-sync\webdav.ini`（QiwoDeployer 同一份） | DPAPI 密文写在同文件的 `password_dpapi` |
| macOS | `~/Library/Rime/.qiwo-sync/webdav.plist`（Qiwo.app 同一份） | 系统钥匙串，服务名 `im.rime.inputmethod.Qiwo.webdav` |
| Linux | `$XDG_CONFIG_HOME/qiwo/webdav.conf`（ibus 引擎同一份，GKeyFile 格式） | Secret Service（GNOME Keyring / KWallet），schema `im.qiwo.webdav`、属性 `service=qiwo-webdav` |

Linux 上没有可用的 Secret Service 时（无 D-Bus、没有钥匙环守护进程、用户拒绝
解锁），回落到把明文写进 `webdav.conf` 并标 `password_storage_mode=local-file`
——与 qiwo-lin 引擎的行为逐字一致。

早期版本的助手在 Linux 上用的是自己的 `<Rime 用户目录>/.qiwo-sync/webdav.ini`，
与引擎那份互不相干，在一边配了另一边看不见。现在首次加载时会自动迁移一次
（读旧 ini → 写 `webdav.conf` + 钥匙环 → 抹掉旧 ini 里的明文密码键）。

GKeyFile 的转义规则由 `keyfile` 模块实现，带单元测试且不加 `cfg`——这块要跟
qiwo-lin 的 C 侧逐字对齐，写错的后果是「在助手里配了、引擎看不见」，
而那种故障只在真机上才暴露。

## 构建

需要 Rust 1.88+ 与平台 WebView（Windows 自带 WebView2；Linux 需
`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`libayatana-appindicator3-dev`、
`librsvg2-dev`、`patchelf`）：

```sh
cargo tauri dev   # 或 cd src-tauri && cargo run
```

前端为纯静态页面（`dist/`），无 Node 依赖，也没有构建步骤——
所以 CI 里额外做了 JS 语法检查和「前端 `invoke` 的命令名 vs Rust
`generate_handler!` 注册表」的对账，这两类错编译器都看不见。

## CI

- `commit-ci.yml`：所有分支（tag 除外），只跑 ubuntu，`cargo check` + clippy + rustfmt + 上面两项前端检查。
  `install_ime_update` 的 Linux 实现在 Windows/macOS 上被 `cfg` 掉，只有这个 job 会真正编到它。
- `release.yml`：只在 `companion-v*` tag 上跑，windows + macOS + ubuntu 三 OS 打包并发布到 qiwo-releases。
