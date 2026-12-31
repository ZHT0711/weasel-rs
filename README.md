# 小狼毫 RS 输入法

基于 中州韵输入法引擎 / Rime Input Method Engine 的 Windows 输入法

项目主页：[https://rime.im](https://rime.im)

项目使用 [BSD-3-Clause](LICENSE) 开源许可，

本项目基于诸多开源组件及技术，其许可清单见 [第三方许可清单](THIRD-PARTY-LICENSES.txt)。

下载最新版本：[Releases](https://github.com/ksqsf/weasel-rs/releases)

## 安装与使用

软件适用于 Windows 10 (1809 版本及以上) ~ Windows 11，
部分功能要求具有 Windows 10 (版本 1903) 或更新版本的操作系统。

安装完成后，选择*输入法指示器*中的 Rime 图标，开始使用小狼毫进行输入。
右键输入法状态指示器（或在设置中开启托盘图标后，右键系统*托盘区* Rime 图标），
可通过设置 / 用户文件夹对小狼毫及 Rime 输入引擎进行自定义配置。

Rime 配置决定输入法的输入方案与交互，见 [Rime定制指南](https://github.com/rime/home/wiki/CustomizationGuide) 进行配置。

小狼毫配置决定输入法的外观、与操作系统和应用的交互方式，见程序附带【设置】应用或源码中的配置文件 schema 进行配置。

小狼毫 RS 运行时不直接读取小狼毫 (C/C++版) 的 `weasel.yaml` / `weasel.custom.yaml`，但可在 **设置 → 常规 → 用户方案文件夹** 附近点击 **从官方小狼毫导入…**，只读导入受支持的行为与应用设置（`global_ascii`、`style/inline_preedit`、`style/preedit_type`、`show_notifications`、`show_notifications_time` 与 `app_options`）到 `weasel.custom.json`；旧版配色方案、字体与布局等外观项仍需在主题设置中单独配置。

### 切换用户方案文件夹

在 **设置 → 常规 → 用户方案文件夹** 中选择已有的 Rime 目录，也可以直接填写本地绝对路径（如 `D:\输入法\Rime`）。
保存时会在后台创建缺少的文件夹并检查写入权限。检查超时会保留原配置。安装了 Windows App Runtime 2.x 的 Windows 11 设备优先使用 Windows App SDK 的异步文件夹选择器。其他环境自动使用系统文件夹对话框。
输入框下方的 **当前使用** 显示算法服务实际启用的路径。点 **打开当前文件夹** 可以直接查看其中的方案和词库。服务停止或状态不可用时，可以点 **刷新状态** 重新查询。
点击 **保存并应用** 后，Rime 会使用该目录的方案、用户词库和编译结果。原目录保留，切换时不会复制或移动文件。
只切换目录时，小狼毫会重启算法服务，保留运行中的候选窗进程。同时更改主题等其他配置时，两项服务都会重启。
如果新目录还没有编译过方案，切换成功后会询问是否立即部署。取消后仍使用该目录，稍后可从输入法菜单选择 **重新部署 Rime**。

点击 **仅保存** 后，菜单里的 **用户文件夹**、**同步用户数据** 和 **重新部署 Rime** 仍使用当前目录，直到应用新设置或下次启动。
从托盘选择 **同步用户数据** 时，正在运行的算法服务会暂时停止，同步结束后自动恢复。已手动停止的服务会保持停止。若同步超时，备份可能不完整，请重新同步。
如果切换时目标正被其他小狼毫 RS 实例占用，当前服务会继续使用原目录。释放占用后再点击 **保存并应用**，或改选其他目录并重新保存。
如果重新启动小狼毫时自定义目录不可用，可从启动提示打开设置改选目录。取消提示后，也可从托盘菜单重试启动算法服务。
**恢复默认** 会清除个人覆盖，重新继承安装配置。将输入框留空可直接使用 `%APPDATA%\Weasel-RS\Rime`。
目录选择保存在默认目录的 `weasel.custom.json` 的 `user_data_dir` 字段中。该文件和用户 WASM 主题不随方案目录移动。

## 自定义皮肤

小狼毫通过 wasm 提供自定义皮肤接口，但目前并不保证接口稳定。
`themes/wasm/` 下包括 SDK 及自带主题源码，可供参考。

## 构建

开发构建：

```powershell
# 首先下载构建所需要的组件
.\scripts\download_librime.ps1
.\scripts\download_vcredist.ps1
cargo build --workspace --release
```

发布构建：

```powershell
# 构建输入法及安装包
.\scripts\build-release.ps1
.\scripts\build-installer.ps1
```
