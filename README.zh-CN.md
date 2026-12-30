# FetchDock 下载坞

[English](README.md) · 简体中文

FetchDock 是一个用 Rust 和 Tauri 2 构建的桌面下载工具。它可以批量下载 GitHub、Gitee、GitLab、GitCode、Gitea 仓库最新正式 Release 的附件，也可以管理和下载普通 HTTP(S) 文件直链。

![FetchDock 的 GitHub Release 附件列表](docs/fetchdock.png)

## 快速上手

安装包发布后，可在 [GitHub Releases](https://github.com/sliencio/fetchdock/releases) 下载。

### Git Release

1. 打开「Git 仓库」，点击「添加仓库」。
2. 粘贴仓库主页或 Releases 地址，也可以输入 `owner/repo`。GitHub、Gitee、GitLab、GitCode 地址会自动识别；自建的 GitLab、GitHub Enterprise 或 Gitea 主机需要手动选择服务商。
3. 点某个附件旁的下载按钮可单独下载。也可以点「下载全部附件」，或从侧栏点「下载全部仓库」。
4. 在「设置」中选保存目录，也可以启用源码压缩包下载（GitHub 和 GitLab 提供）。

单个附件直接存到下载目录。下载全部附件时，会在下载目录下建一层 `<仓库所有者>-<仓库名>-<版本>` 子目录。GitHub 提供 SHA-256 时，FetchDock 会校验附件并复用已校验的文件。同名文件可以编号另存，移除仓库记录也会保留已下载的文件。

**私有仓库**需要对应服务商的访问令牌，在「设置 → 私有仓库访问」中填写：GitHub 可用细粒度令牌并选择目标仓库、把 `Contents` 设为 `Read-only`；Gitee 或 GitCode 填私人令牌；GitLab 用带 `read_api` 权限的个人访问令牌；Gitea 用访问令牌。在 macOS 或 Windows 勾选「在此设备记住令牌」后，令牌存入系统凭据库，下次启动会自动读取。令牌只会发送给仓库所属服务商；Release 附件通过 HTTPS 下载，因此私有下载无法使用 SSH 密钥。 [创建 GitHub 令牌](https://github.com/settings/personal-access-tokens/new)

在「设置 → 关闭窗口时」可以选择关闭窗口即退出应用，或在 Windows 和 Linux 上最小化到系统托盘；macOS 下点击 Dock 图标即可恢复窗口。

### 文件直链

1. 切换到「直链下载」，添加完整的 HTTP 或 HTTPS 文件地址。
2. 可指定文件名，或由服务器响应和链接自动识别。
3. 点单行下载按钮或「下载全部链接」，文件保存到 `<保存目录>/Direct Downloads/`。

应用会记住仓库、直链和保存目录。带查询参数的直链会按完整地址保存在本机。需要网页登录或点击按钮的网盘分享页，请先在浏览器获取实际文件地址。

## 应用更新

点「检查更新」，FetchDock 会查询 GitHub 上的最新正式版本。有新版签名更新包时，可点「立即更新」，安装后会重新打开应用。只有普通安装包的 Release 会提供 GitHub 下载入口。首次需手动安装 0.4.0 或更新版本，之后才能在应用内更新。

## 界面语言

首次运行会检测系统首选语言，未匹配时使用英语。打开「设置 → 语言」可手动切换或恢复跟随系统，选择会保存在本机。

支持简体中文、英语、西班牙语、法语、葡萄牙语、俄语、日语、德语、印地语和阿拉伯语。阿拉伯语采用从右到左的界面布局。

## 从源码运行

需要 Node.js 22 或更新版本、npm 和 Rust stable。

```sh
git clone https://github.com/sliencio/fetchdock.git
cd fetchdock
npm ci
npm run tauri -- dev
```

## 打包

| 平台 | 命令 | 输出目录 |
| --- | --- | --- |
| macOS，当前机器架构 | `./scripts/package-mac.sh` | `package/macos/`，DMG 和 APP |
| macOS，Apple Silicon 与 Intel 通用 | `./scripts/package-mac.sh universal` | `package/macos/`，通用 DMG 和 APP |
| Windows | `scripts\package-win.bat` | `package\windows\`，NSIS 安装包 |

macOS 需要 Command Line Tools。脚本默认使用本地临时签名。Windows 需要 MSVC Rust 工具链、Visual Studio Build Tools 的「使用 C++ 的桌面开发」组件及 WebView2。每次打包会先清理对应平台的旧构建产物。

### GitHub Actions

在 **Actions → Package and release → Run workflow** 手动运行，会并行构建 macOS 通用 DMG 和 Windows x64 安装包。打包结果可从运行记录的 Artifacts 下载。开启 **Publish Release** 后，构建成功时会同时发布两个安装包、签名更新产物、`latest.json` 和 SHA-256 校验文件。

推送与应用版本一致的标签（例如 `v0.3.0`）也会触发构建与发布。发布新版本前，请同步更新 npm 和 Cargo 的版本及锁文件，以及 `src-tauri/tauri.conf.json`。

官方 CI 使用仓库密钥 `FETCHDOCK_UPDATE_SIGNING_KEY` 签名。如果签名私钥有密码，还需配置 `FETCHDOCK_UPDATE_SIGNING_PASSWORD`。后续版本应使用同一把签名密钥，已经安装的版本才能验证更新。本地打包脚本在设置 `TAURI_SIGNING_PRIVATE_KEY` 时也会生成签名更新产物。

## 问题反馈

欢迎大家提 Issue，报告问题、建议新功能，或分享你希望支持的下载来源。报告问题时，建议附上操作系统、应用版本、复现步骤及错误截图。截图和链接可以先遮掉令牌及其他私有信息。 [提交 Issue](https://github.com/sliencio/fetchdock/issues/new) · [查看已有 Issues](https://github.com/sliencio/fetchdock/issues)

## ☕ 请我喝咖啡

如果 FetchDock 对你有帮助，欢迎用支付宝扫一扫，请我喝杯咖啡。谢谢支持！

<img src="docs/alipay-coffee.png" alt="支付宝赞赏收款二维码" width="280">
