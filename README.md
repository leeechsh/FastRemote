# FastRemote

[![release](https://img.shields.io/github/v/release/leeechsh/FastRemote)](https://github.com/leeechsh/FastRemote/releases/latest)
[![license](https://img.shields.io/github/license/leeechsh/FastRemote)](LICENSE)

FastRemote 是低延迟的远程桌面。在几台电脑上登录同一个账号，它们就会出现在首页，点一下就能控制，不用记 IP，也不用设置路由器。Windows 和 macOS 可以互相控制，手机和平板可以控制电脑。

[安装](#安装) · [开始使用](#开始使用) · [使用说明](docs/guide.md) · [性能和原理](docs/performance.md) · [编译](#编译)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/home-dark.png">
  <img src="docs/images/home-light.png" alt="FastRemote 首页：账号、我的设备和这台电脑">
</picture>

- **账号里的电脑自动出现**：首页列出它们，并标明在线还是离线。同一账号不用配对，密码只问一次。
- **在哪都能连**：自动选择局域网、直连或中继，途中换路不断开会话。
- **清晰流畅**：原生分辨率，最高 144 fps，画面的采集、编解码和显示都由 GPU 完成。
- **不登录也能用**：在同一个局域网里，可以直接连接搜索到的电脑。

## 安装

| 平台 | 系统要求 | 下载 |
|---|---|---|
| Windows x64 | Windows 10 / 11 | [FastRemote-windows-x64-setup.exe](https://github.com/leeechsh/FastRemote/releases/latest/download/FastRemote-windows-x64-setup.exe) |
| macOS（Apple 芯片） | macOS 14 | [FastRemote-macos-arm64.pkg](https://github.com/leeechsh/FastRemote/releases/latest/download/FastRemote-macos-arm64.pkg) |
| macOS（Intel） | macOS 14 | [FastRemote-macos-x64.pkg](https://github.com/leeechsh/FastRemote/releases/latest/download/FastRemote-macos-x64.pkg) |

安装包没有商业代码签名，第一次运行会被系统拦截：

- **Windows**：在 SmartScreen 提示中选择「更多信息 → 仍要运行」。
- **macOS**：在「系统设置 → 隐私与安全性」中点「仍要打开」。

手机和平板只能当控制端，在 Releases 里单独下载：

| 平台 | 账号登录 | 下载 |
|---|---|---|
| iOS / iPadOS 16 | 支持 | [FastRemote iOS](https://github.com/leeechsh/FastRemote/releases?q=FastRemote+iOS)，没有签名，要用 AltStore、SideStore 或 Sideloadly 加自己的 Apple ID 安装 |
| Android 8.0 | 还不支持，只能连局域网里的电脑 | [FastRemote Android](https://github.com/leeechsh/FastRemote/releases?q=FastRemote+Android) |

## 开始使用

1. 在两台电脑上打开 FastRemote，在「首页」点「使用 Microsoft 登录」，用同一个账号。
2. 在要被控制的电脑上，打开首页的「允许我的设备控制这台电脑」。macOS 还要授予「屏幕录制」和「辅助功能」权限。
3. 在另一台电脑的「我的设备」里点「连接」，输入对方首页显示的密码。以后直接点「连接」就行。

**不想登录时**，两台电脑要在同一个局域网里：在被控端的「本机」页启用「允许其他设备控制这台电脑」，再到控制端的「局域网」页选择搜索到的电脑，或输入它的 IP。

也可以从命令行直接连接：

```bash
FastRemote 192.168.1.20 --password 123456 --fps 120
```

快捷键、命令行参数、端口和文件位置见[使用说明](docs/guide.md)。

## 怎么连上

| 方式 | 要登录吗 | 走哪条路 |
|---|---|---|
| 首页「我的设备」 | 要 | 经 FastPeer 网关找到对方，再自动选择局域网、直连或中继 |
| 「局域网」页 | 不要 | 直接连接对方的 IP，不经过网关 |

- **网关**负责登录和帮两台电脑找到对方。走局域网或直连时，画面和操作不经过它。
- **中继**只在直连不通，或者直连还没有建立时使用，转发的是加密后的数据。账号要由网关管理员开通才能用中继；没有开通时，两边的网络都不允许直连就连不上。
- **默认网关**由个人维护，不保证一直可用。有自己的 FastPeer 网关时，可以在「设置」里导入它的登录配置。

会话中的统计信息会显示当前走的是局域网、直连还是中继。

## 功能

| | |
|---|---|
| 画面 | H.264 / HEVC，可选 4:4:4 清晰文字；码率 2–400 Mbit/s，根据网络状况自动调整 |
| 多显示器 | 会话中切换显示器；超级屏：把对方所有窗口集中到一块自选分辨率的虚拟显示器 |
| 副屏 | 把手机、平板或另一台电脑用作扩展显示器 |
| 键盘和鼠标 | 光标在控制端本地绘制；游戏模式发送鼠标相对位移；Windows 和 Mac 互控时 Ctrl 与 ⌘ 默认互换 |
| 剪贴板和文件 | 双向同步文本、图片和文件；拖放发送文件和文件夹，浏览并下载对方的文件 |
| 声音 | 被控端的系统声音，48 kHz 立体声 |
| 隐私 | 隐私屏：被控端显示器显示黑屏或指定图片；熄屏：被控端显示器不输出画面 |
| 锁屏和 UAC | Windows 安装系统服务后，可以操作锁屏、登录界面和 UAC 弹窗 |
| 无显示器 | 被控端没有可用显示器时，自动创建虚拟显示器 |
| 浏览器控制 | 同一个局域网里的手机或电脑不装程序，用浏览器打开被控端提供的网页就能控制 |

各项功能的条件和限制见[使用说明](docs/guide.md#功能一览)。

## 安全

- **经网关连接时**，会话端到端加密，两端核对对方的设备密钥。第一次连接时会记下密钥，以后变了就中止连接，不会发出密码。
- **在局域网里连接时**，用 SPAKE2 和 AES-256-GCM 加密，密码不在网络上传输。

> [!WARNING]
> 知道密码的人可以操作被控端，并读取其登录用户的文件。请使用较长的密码，不要将端口映射到公网。
>
> 以下两种情况在局域网里没有加密，只应在可信的网络中使用：对方是还不支持加密的旧版；在浏览器里经一台电脑控制局域网中的另一台时，这两台电脑之间的那一段。

## 性能

被控端为 Mac mini M4，画面 3840×2160，显示器 144 Hz，在局域网中直接连接：

| 拖动窗口、滚动 | 整幅 HEVC | HEVC 局部更新 |
|---|---|---|
| 帧率（本机回环） | 约 100 fps | **139–143 fps** |
| 采集到显示的延迟（Windows 控制端） | 15.5 ms | **6.5 ms** |
| 100 Mbit/s 链路 | 72 fps，33 ms | 105–132 fps，16 ms |

延迟不含显示器自身的扫描和响应时间。这些数据由 uulan 项目测得，测试方法和其他场景见[性能测试](docs/performance.md#性能测试)。

**局部更新**只处理画面里变化的部分，不必每帧编码全部像素：平移的内容发送复制指令，新露出的内容才交给硬件编码器，光标和打字这类小变化直接无损发送。

![整幅编码每帧编码整个画面，局部更新只编码新露出的区域](docs/images/regions.svg)

它目前只在被控端为 macOS 时启用，手机 App 作为控制端时也接收整幅画面。实现细节见[局部更新](docs/performance.md#局部更新)。

## 架构

```
屏幕采集 → 缩放、转 NV12 → 硬件编码 → 分片发送 → 重组、NACK 重传 → 硬件解码 → 显示
```

| | macOS | Windows |
|---|---|---|
| 采集 | CGDisplayStream / ScreenCaptureKit | DXGI Desktop Duplication |
| 编码 | VideoToolbox | NVENC / AMF / QSV |
| 解码 | VideoToolbox | Media Foundation / D3D11VA |
| 显示 | AVSampleBufferDisplayLayer | D3D11 flip 交换链 |

| 目录 | 内容 |
|---|---|
| `crates/core`、`crates/host-core` | 控制端和被控端的协议、会话和码率控制，各平台共用（Rust） |
| `crates/ui` | 主窗口和托盘，Windows 和 macOS 共用 |
| `client`、`host` | 桌面程序，以及 Windows（Rust）和 macOS（Swift）各自的采集、编解码和显示 |
| `mobile` | Android 和 iOS 控制端 |
| `fastwire` | 网络引擎 [FastWire](https://github.com/leeechsh/FastWire)，负责打洞、中继和选路，git 子模块 |

完整的代码结构见[编译和发版](docs/development.md#代码结构)，线路格式见 [PROTOCOL.md](PROTOCOL.md)。

## 编译

需要 Rust stable 和 `wasm32-unknown-unknown` 目标。macOS 另需 Xcode，Windows 另需 Visual Studio 生成工具和 NSIS。

macOS：

```bash
tools/package-mac.sh
```

Windows：

```powershell
.\tools\package-windows.ps1
```

这样编译出来的程序只能在局域网里用。要用账号连接，先按 [FastWire 的说明](https://github.com/leeechsh/FastWire#构建)编译网络引擎，再用环境变量告诉打包脚本它在哪里：macOS 设 `FASTREMOTE_ENGINE_LIB` 为 `libfastp2p.dylib` 的路径，Windows 设 `FASTREMOTE_ENGINE_DIR` 为 `fastp2p.dll` 和 `libwinpthread-1.dll` 所在的文件夹。

移动端编译、签名、测试和发布流程见[编译和发版](docs/development.md)。

## 和 uulan 的关系

FastRemote 基于 [jizizr/uulan](https://github.com/jizizr/uulan) 修改，单独发布和更新。远程画面和操作沿用 uulan，并持续合并它的更新；账号、首页和经网关的连接是 FastRemote 加的。

- 局域网里两者协议相同，可以互相连接。
- 两者用同样的端口，同一台电脑上不要同时运行。
- 第一次打开时会读入 uulan 的设置和设备列表。
- uulan 的设备码连接默认不编译，见[外网直连](docs/guide.md#外网直连)。
- 手机端和部分代码仍沿用 uulan 的名字，方便合并。

## 致谢

感谢 uulan 的作者和贡献者。局部更新由 [@EdwinHu-OvO](https://github.com/EdwinHu-OvO) 发起（[#22](https://github.com/jizizr/uulan/pull/22)、[#26](https://github.com/jizizr/uulan/pull/26)）。感谢 [LINUX DO](https://linux.do/) 社区。

## 许可

[MIT](LICENSE)
