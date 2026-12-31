<div align="center">
<img src="resources/logo.svg" width="104" height="104" alt="ArgusPro">

# ArgusPro

Windows x64 任务管理器、IPv4 路由管理与可选的应用分流工具

[下载便携版](https://github.com/ZYL88669/ArgusPro/releases/latest) · [问题反馈](https://github.com/ZYL88669/ArgusPro/issues/new/choose) · [讨论区](https://github.com/ZYL88669/ArgusPro/discussions) · [更新记录](changelog/zh-CN.md) · [上游项目](https://github.com/Ray-lea/Argus) · [许可证](LICENSE)
</div>

## 应用分流（实验性）

从发行版下载带分流组件的压缩包，完整解压后打开「路由 → 应用分流」。可多选 EXE、递归扫描文件夹或选择 Windows 系统应用，为同组程序指定出口网卡。主开关默认关闭，开启需要管理员权限。基础包可以编辑规则，不含驱动。详见[使用范围、限制和构建方法](tools/app-routing/README.md)。

## 下载和使用

下载最新发行版的 Windows x64 ZIP，核对同一版本的 `SHA256SUMS.txt`，解压后运行 `ArgusPro.exe`。更新前请先退出托盘里的旧版本，并保留旧文件。已启用管理员启动或任务管理器替换时，请在设置中核对对应组件版本。

在「关于」页点击「问题反馈」可打开本仓库的 GitHub Issues，使用问题和建议也可在讨论区交流。公开提交前请移除诊断信息中的个人数据和内部网络地址。

## 使用路由页

运行便携版，选择「连接」右侧的「路由」。窗口较窄时导航栏只显示图标。可用 Ctrl+6 打开路由页，Ctrl+F 查找目标、下一跳、网卡或备注。

- 点击「＋」或按 Insert，输入单个 IPv4 地址或网段。支持粘贴 CIDR，例如 `198.51.100.0/24`。地址范围按前缀自动换算。
- 选择与网关同子网的本机 IPv4 地址，填写下一跳和路由跃点数。需要持久保存时选中「重启后保留」。备注仅保存在当前用户的本地设置中。
- 双击自定义路由进行编辑，右键菜单提供删除操作。应用前请核对影响范围和网卡。系统可能请求管理员权限。
- F5 刷新。程序读取活动路由，并核对永久存储中的对应项。直连、本机、广播和组播等系统路由不可编辑，永久存储中未激活的条目不在列表内。
- 手动默认路由（`0.0.0.0/0`）可新增、编辑和删除，并可按需选择「重启后保留」。系统或 DHCP 保护的网关不可修改或删除，但仍可调整网卡跃点。
- 右键可将默认路由设为首选，或切换自动、手动网卡跃点。路由跃点与网卡跃点分别计算；断线或合计跃点并列时需核对。调整网卡跃点只作用于当前活动配置，并会影响同一网卡上的其他 IPv4 路由。
- 默认路由变更按需请求管理员确认。确认后可在 15 秒内保留更改或立即还原；未确认将尝试自动还原。
- 变更可能中断连接。遇到错误请先刷新核对当前状态，避免重复应用。编辑不同目标时会先添加并验证新路由，再移除原路由。若原路由在此期间发生变化，两条路由可能同时保留。

使用 Windows 自带的 Windows PowerShell 和 NetTCPIP 模块。列表和首选状态反映本机选路配置，不保证互联网或远端服务可达；失败时请刷新核对。当前发布为独立便携版，请从本仓库的 Releases 下载更新。保留上游签名验证，不使用上游更新镜像。

## 构建和验证

需要 x64 Windows、Rust MSVC 1.100.0 或更高版本、Visual Studio C++ Build Tools、Windows SDK、Node.js 26.13.1 与 pnpm 12.26.0。在仓库根目录执行以下命令。

```powershell
pnpm install --frozen-lockfile
node scripts/build.mjs
cargo test --locked -p argus --lib -- routes::tests
pwsh -NoProfile -File scripts/test-routes.ps1
pnpm i18n
```

默认输出为 `target\release\argus.exe`，可改名为 `ArgusPro.exe`。辅助程序由构建脚本嵌入主程序。离线测试用内存中的路由表代替 Windows 写入操作。真实增删改和重启持久性需要在可恢复的独立系统上验证。

## 开源与修改说明

ArgusPro 是 [Argus v0.8.0](https://github.com/Ray-lea/Argus/tree/v0.8.0) 的独立派生项目。原作者和贡献者保留原有版权。2026-12-17 的改动包括新增原生路由页、Windows 路由适配层、九种语言的界面文本、应用标识、原创磨砂玻璃图标和独立发布配置。上游发布、签名和站点工作流仅存档于 `.github/upstream-workflows`，不会在本仓库触发。

本项目延续 **AGPL-3.0-or-later**。分发时请保留版权、许可和修改声明，并按许可提供完整对应源码。参阅 [原版说明](README.upstream.md)、[第三方声明](THIRD-PARTY-NOTICES.txt) 和 [隐私说明](PRIVACY.md)。本项目与微软及 Argus 上游维护者没有官方隶属关系。

## English

ArgusPro is an independent Windows x64 fork of Argus v0.8.0 under the GNU AGPL v3 or later. The December 17, 2026 changes add a native IPv4 Routes tab, local route management, nine UI translations, a new icon and separate application identity. Select Routes next to Connections, press Insert to add, double-click to edit, right-click to remove, or press F5 to refresh. Check the affected prefix before granting elevation. The portable build is distributed through this repository's Releases with corresponding source.
