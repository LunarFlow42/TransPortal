# 更新日志

## v0.1.4

### OCR 与截图

- 离线 OCR 升级至 **PP-OCRv6 small FP32**，内置模型和字典，使用纯 Rust **RTen** 推理，无需 Microsoft ONNX Runtime DLL。
- 设置页用双行文字样图测速，分别显示预热耗时和三次热识别的中位数。
- 改善 Windows 无边框全屏游戏的首帧捕获，避免截图仍显示上一帧。必要时改抓显示器或走后备捕获路径。
- 截图对照翻译和原图覆写支持复制完整分辨率的译图和保存 PNG。OCR 状态暂时读取失败时，主页保留禁用入口，提供自动重试与手动重试。

### 朗读、查词与设置

- Kokoro 离线朗读使用 **FP16 + RTen**，保留五种英美音色、语速和试听；已移除 INT8 档。已有 FP16 权重和音色可直接复用；仅装过 INT8 时，需要从设置中安装 FP16。
- 新增 Bilibili Index-Translate 翻译源，支持导入 Subloom 的字幕生词记录。
- 快捷键清空后重启仍保持禁用，中文就绪状态使用界面字体。关于页新增「自动检查更新」开关，关闭后仍可手动检查。

### Linux Wayland

- 接入桌面 Portal 快捷键与截图、AT-SPI 选词和 Wayland 剪贴板。可选 KDE/KWin 扩展提供鼠标旁浮层、双复制、落墨和兼容输入框的原地替换。
- 本次 Release 提供 Windows x64 安装包。Linux 的依赖、构建方法及功能边界见 [Wayland 适配说明](https://github.com/LunarFlow42/TransPortal/blob/v0.1.4/docs/LINUX_WAYLAND.md)。

### 贡献致谢

感谢 [@Simon404Error](https://github.com/Simon404Error) 提交 [PR #1](https://github.com/LunarFlow42/TransPortal/pull/1)，贡献了快捷键空置持久化、自动检查更新开关、截图对照译图导出及 OCR 启动恢复。

[完整改动：v0.1.3…v0.1.4](https://github.com/LunarFlow42/TransPortal/compare/v0.1.3...v0.1.4)
