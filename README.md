# MeetingCapture

开会时，选中共享课件的窗口。每次翻页后，MeetingCapture 会等画面稳定，再把这一页存成 PNG。会后可以挑几页导出，也可以把整场会议的课件合成 PDF。

[下载 Windows x64 版](https://github.com/habacat/MeetingCapture/releases/latest/download/meeting_capture.exe) · [版本说明与校验值](https://github.com/habacat/MeetingCapture/releases/latest) · [使用说明](docs/USER_GUIDE.md)

适用于 Windows 10 22H2 或 Windows 11 x64。下载后直接运行 `meeting_capture.exe`，无需安装。

想腾出桌面，开始采集后点 **后台采集**。工作台会收进托盘，会议窗口放到其他窗口后面，截图和已开启的录音继续。别把会议窗口本身最小化，否则采集会暂停。

选好窗口后，可以在工作台切换 **完整悬浮窗**、**精简悬浮窗** 或 **关闭**。背景色和透明度在 **设置 → 悬浮窗** 中调整。默认允许远控和整屏共享显示悬浮窗，可在同一处关闭。

需要回听时，开始前把右上角的 **不录音** 改成 **录系统声音** 或 **系统声音和麦克风**。停止采集后，打开 **历史课件**，选一张截图，点 **从本页播放**。

系统声音会包含默认播放设备上其他应用的声音。录音前请征得参会人同意。文件保存在本机，默认目录是 `%LOCALAPPDATA%\MeetingCapture`。

![历史课件和录音打点示例，使用模拟会议数据](docs/images/gallery.png)

## 开发与验证

- [构建与测试](docs/BUILD.md) 说明如何从源码运行、验证和打包 Windows 版本。
- [架构与维护](docs/ARCHITECTURE.md) 说明线程分工、时序和数据恢复。
- [验证记录](docs/TEST_REPORT.md) 列出已测范围和仍需实测的场景。
- [性能对照](docs/PERFORMANCE.md) 记录历史课件加载、画面分析、去重和 PDF 导出的五轮实测。
- [MIT 许可证](LICENSE) · [第三方许可](docs/THIRD_PARTY_LICENSES.md)
