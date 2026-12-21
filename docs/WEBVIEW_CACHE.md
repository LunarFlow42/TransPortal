# WebView2 磁盘缓存

Windows 上的 `%LOCALAPPDATA%\com.transportal.app\EBWebView` 是 WebView2 用户数据目录。
其中 `Default\Code Cache\js` 保存 JavaScript 编译缓存；`index-dir` 保存缓存条目的索引，
用于查找、恢复和管理同级缓存文件。索引及缓存都可以重建，但不应在应用运行时直接删除。

## 自动维护配置

`src-tauri/tauri.conf.json` 提供构建时配置，修改后需要重新构建应用：

```json
"plugins": {
  "webview-cache": {
    "enabled": true,
    "maxBytes": 33554432,
    "checkIntervalSecs": 1800
  }
}
```

- `enabled`：是否自动维护，默认开启。
- `maxBytes`：每个 WebView2 profile 的 `Cache` 与 `Code Cache` 合计清理阈值，默认 **32 MiB**。
- `checkIntervalSecs`：启动时检查一次，此后默认每 **30 分钟**检查。容量和间隔必须大于零。

程序通过 WebView2 查询实际 profile 路径，因此自定义数据目录及环境变量覆盖也适用。
多个窗口共用的 profile 每轮只检查一次。目录大小在工作线程测量，超过阈值后在 WebView2
所属 UI 线程调用官方 `ICoreWebView2Profile2::ClearBrowsingData(DISK_CACHE)`，异步等待完成。
检查和清理失败只记录诊断信息，不阻止窗口使用；应用退出时结束维护任务。

该操作仅清理可重建的浏览器磁盘缓存，保留 cookies、localStorage、IndexedDB、网站权限，
以及独立存放的设置、词库、学习数据和 OCR/TTS 模型。无需重新载入窗口；后续加载可能需要
重新读取资源和编译脚本。其他系统不会执行 Windows WebView2 维护。

## 范围与限制

这是一项定期清理策略，**不是整个 `EBWebView` 的硬容量上限**。缓存可能在两次检查之间
短暂超过阈值；清理期间文件的实际释放和后续缓存重建也由 WebView2 管理。运行时下载的
`component_crx_cache`、过滤规则、证书和语音组件不属于这个阈值，不禁用其更新。

不使用 `clear_all_browsing_data` 或 `ClearBrowsingDataAll`，避免重置用户存储。
也不依赖 Chromium 的 `--disk-cache-size` 等开关：它们只是缓存容量提示，微软不建议
把浏览器实验/诊断开关作为正式应用的长期配置。

当前开发与正式运行仍使用原有的数据目录规则。开发热更新产生的缓存也会受到同一维护策略
管理；需要比较正式版的自然增长时，应在独立的开发应用标识/数据目录下进行调试。

## Windows 验证

使用重新构建的应用验证以下场景：

1. 启动前已有超过阈值的 `Cache`/`Code Cache`，启动后观察缓存回落。
2. 持续运行并积累超过阈值的缓存，观察下一次定时检查后的占用。
3. 清理前后确认语言、浮层尺寸、主要设置和学习数据仍保留，设置窗口、快捷键、截图选区
   及浮层显示/隐藏正常。

Linux 的文件测量测试和 Windows 交叉编译只能覆盖策略边界、配置及接口类型检查；实际的
WebView2 缓存释放、文件占用和窗口交互仍需要在 Windows 桌面上验证。

参考：

- [管理 WebView2 用户数据目录](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/user-data-folder)
- [清理浏览数据](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/clear-browsing-data)
- [选择性清理接口](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2profile2)
- [WebView2 浏览器开关的适用范围](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags)
