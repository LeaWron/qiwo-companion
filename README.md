# qiwo-companion

齐我输入法桌面伴侣使用 Tauri + Rust 自研，按 [GNU GPL v3 或更高版本](LICENSE)（GPL-3.0-or-later）开源。

应用支持 Windows、macOS 和 Linux，
承载现代设置界面：WebDAV 同步、更新检查与安装。
以 crate 方式直接链接 `qiwo-sync-core`（子模块），与各端共用同一套同步协议。
配置文件不是助手自己定的，而是**跟着各平台输入法本体走**，见下。

Linux 支持 IBus 与 Fcitx5 两种原生输入法，均使用共享助手与同步核心。
Fcitx5 优先验证 X11；Wayland 后续验证。各平台的完整同步由原生输入法负责
等待输入空闲、安全导出和导入，WebDAV 传输期间允许正常输入。

同步只根据实际应用到本机的变更行动：其他设备的学习词库快照变化才导入；
配置、方案及基础词典变化保留为待部署，用户通过“查看变更文件”和“立即部署”处理。
设备备份缓存和无法确认用途的文件保留检查记录；内部文件及仅上传的文件不触发部署。
待处理记录保存在用户目录，重启后保留；成功合并或部署只清除操作开始时捕获的变更。

## 当前同步内容管理

采用原目录设备残留清理，不再迁移到新空间。文末提供操作说明。

## 分发方式

**不单独安装。** 三端的输入法安装包都把助手打包在里面：

| 平台 | 位置 | 装入方 |
|------|------|--------|
| Windows | `<安装目录>\qiwo-companion.exe` | NSIS 安装器 |
| macOS | `Qiwo.app/Contents/Helpers/qiwo-companion.app` | 打包脚本嵌入 |
| Linux | `/usr/libexec/qiwo/qiwo-companion` | tar 包的 `install.sh` |

各端从输入法的托盘/面板菜单「齐我助手」拉起。`companion-v*` 这个发布通道只是
给各端打包时取用裸产物，用户不需要去下载。

助手使用统一的 `companion-v*` 更新渠道。0.1.17 起，Windows、macOS、IBus 和
Fcitx5 都提供独立的“更新助手”，与“更新输入法”分别操作。Windows 原地替换；
macOS／Linux 安装到用户数据目录 `qiwo/assistant-updates`，无须提权。
发布清单、附件大小和 SHA-256 校验通过，且新版启动确认成功后才切换默认版本；
旧版保留。以后从输入法菜单打开助手，内置启动器会选择校验通过且比内置版本更新的助手。
输入法整包后来内置了更高版本时，优先使用更高版本，不自动降级。

旧输入法整包需先升级一次，部署包含这段启动逻辑的助手；后续助手更新不再依赖
输入法整包发布。Android 仍将共享界面和 JNI 核心内置在 APK 中，随 APK 更新。

## 功能

- ✅ WebDAV 同步配置页 + 手动 同步/推送/拉取（qiwo-sync 引擎直连）
- ✅ 同步内容只读盘点：设备 ID 分组、文件搜索与筛选、本机/云端占用和残留提示
- ✅ 触发前端重新部署（Windows 调 `QiwoDeployer /deploy`、macOS 调 `Qiwo --reload`、Linux `ibus restart`）
- ✅ 更新检查：同时查助手（`companion-v*`）与本机输入法（`win-v*` / `mac-v*` / `ibus-v*`，兼容历史 `lin-v*`）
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
| Linux | `/usr/share/qiwo/VERSION`（或 `/usr/local` 下同名文件）——Linux 没有注册表或包内元数据的等价物，这个纯文本文件是 qiwo-ibus 的 CMake 专门为此装的 |

### 配置存在哪

助手不另立门户，直接读写各平台输入法本体那一份，这样在哪边改都是同一份配置：

| 平台 | 文件 | 密码 |
|------|------|------|
| Windows | `%APPDATA%\Rime\.qiwo-sync\webdav.ini`（QiwoDeployer 同一份） | DPAPI 密文写在同文件的 `password_dpapi` |
| macOS | `~/Library/Rime/.qiwo-sync/webdav.plist`（Qiwo.app 同一份） | 系统钥匙串，服务名 `im.rime.inputmethod.Qiwo.webdav` |
| Linux | `$XDG_CONFIG_HOME/qiwo/webdav.conf`（ibus 引擎同一份，GKeyFile 格式） | Secret Service（GNOME Keyring / KWallet），schema `im.qiwo.webdav`、属性 `service=qiwo-webdav` |

Linux 上没有可用的 Secret Service 时（无 D-Bus、没有钥匙环守护进程、用户拒绝
解锁），回落到把明文写进 `webdav.conf` 并标 `password_storage_mode=local-file`
——与 qiwo-ibus 引擎的行为逐字一致。

早期版本的助手在 Linux 上用的是自己的 `<Rime 用户目录>/.qiwo-sync/webdav.ini`，
与引擎那份互不相干，在一边配了另一边看不见。现在首次加载时会自动迁移一次
（读旧 ini → 写 `webdav.conf` + 钥匙环 → 抹掉旧 ini 里的明文密码键）。

GKeyFile 的转义规则由 `keyfile` 模块实现，带单元测试且不加 `cfg`——这块要跟
qiwo-ibus 的 C 侧逐字对齐，写错的后果是「在助手里配了、引擎看不见」，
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

## 同步内容管理与设备残留清理

Fcitx5 模式通过 `qiwo-companion --frontend fcitx5-rime` 连接原生引擎。系统版使用当前桌面会话和正式 Rime 目录；开发试用版使用其指定实例。更新后重新打开助手，在「管理同步内容」扫描原目录，
选择弃用设备的「预览清理此设备残留」，核对文件和备份位置，暂停其他设备同步，勾选确认后执行。
不修改同步地址；不创建 `.qiwo-managed-v2/`，不执行旧迁移任务。

更新后的客户端仅上传本机的 `sync/<本机ID>/` 快照。已从云端移除的他机缓存会在下次
拉取/同步时先备份再清除。原设备保留本地词库，使用原 ID 即可重新同步，不需要解禁。
已安装的旧客户端必须更新后才能获得这条规则；否则仍可能把旧缓存上传回来。

本机备份在 Rime 用户目录 `.qiwo-sync/cleanup-backups/`。文件变化或部分失败后请重新扫描，
不能重放旧任务；清理范围内的空目录一并移除，非空目录保留，不清空学习词库。执行功能目前仅接入 fcitx5，其他平台保持只读。
详见 [设备残留清理说明](qiwo-sync-core/docs/device-residual-cleanup.md)。

扫描显示本机、云端及清单状态，可按设备、路径和异常状态筛选；文件时间不代表设备是否活跃。
当前设备与公共配置不可清理，盘点不完整时不能执行。清理要求其他设备暂停同步，服务器条件写入仅作为附加检查。

验证：`node tests/content-ui.cjs`、`node tests/cleanup-ui.cjs`、`node tests/fcitx-ui.cjs`，
以及共享核心 `cargo test -p qiwo-sync --test cleanup --test inventory`。

## Fcitx5 应用内更新

系统设置窗口会自动检查独立的 `fcitx5-v*` 正式通道。Linux Fcitx5 模式通过 root 所有的 `/usr/bin/qiwo-fcitx5-update` 用户态组件完成下载校验、词库备份、系统授权安装和输入法恢复，随后重新打开助手以重新绑定新实例。更新期间暂停原生同步状态轮询，避免服务重启时将正常升级误报为断开。

系统组件从 `qiwo-fcitx5 0.1.2` 起分发；隔离运行的助手不能安装系统更新。UI 回归为 `node tests/update-ui.cjs`，覆盖自动检查、未保存配置、进度、取消授权、重启与失败重试。

## 统一助手发布基线

助手使用一条 `companion-v*` 版本线，各平台编译同一提交。三端构建均成功、必需的 Windows 便携程序 / macOS app / Linux deb 均上传并校验后，才公开通用版本；`companion-manifest.json` 记录统一版本、源码提交和附件 SHA-256。中间产物保持草稿，不能进入更新和打包渠道。

Windows、macOS、IBus 在 `companion.lock.json` 固定通用版本与源码提交，Fcitx5 在 `sources.lock.json` 固定相同基线；用 `tools/companion_release.py fetch` 下载并验证，禁止各自取“最新”。Fcitx5 因发行版依赖需要从同一提交重新编译，但正式发布前必须核对同版本通用发布清单。界面分别显示助手版本和输入法版本；Fcitx5 检查更新同时报告通用助手状态，安装仍由输入法整包完成。

## 跨端同步内容管理（0.1.12）

Windows、macOS、IBus、Fcitx5 共用清理预览、确认、备份、执行、报告和取消清理界面。后台根据已安装且正在运行的输入法接口判断能力，不再根据平台名称开放功能。各输入法的原生任务与本机同步、部署互斥，共享核心另提供跨进程文件操作锁。取消只匹配本次预览的任务 ID，已完成的清理不回滚，备份保留。旧输入法没有新接口时显示升级提示，不向旧进程发送未知命令。

Android 独立助手插件的共享界面从 0.1.18 起支持系统安装确认流程；插件打包与输入法宿主适配位于 qiwo-android 的 `plugin/assistant`。插件版本和输入法版本分别检查、安装，输入法仍持有数据和原生维护任务。
