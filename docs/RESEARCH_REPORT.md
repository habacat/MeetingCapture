# MeetingCapture 早期技术选型

> 这份调研保留了 2026 年 12 月 10 日的方案和取舍。当前版本增加了录音、后台预览和导出队列。D3D12 采集也已改用原生 D3D11 接收画面，再通过共享纹理传给 D3D12。维护代码请先看[当前架构](ARCHITECTURE.md)和[实测结果](TEST_REPORT.md)。

> 文档版本：1.0
> 调研日期：2026-12-10
> 适用范围：MeetingCapture Windows x64 本地会议课件自动采集工具（Rust Edition 2024 / `x86_64-pc-windows-msvc`）
> 目标环境：Windows 11（21H2 / 22H2 / 24H2）及 Windows 10 22H2（Build 10.0.19045）

---

## 1. 调研背景与核心约束

MeetingCapture 定位为一款面向 Windows 平台的**轻量级、零网络通信、非侵入式、无损画质**会议课件自动采集工具。根据工程约束，方案必须满足以下不可妥协的前提：

1. **100% 本地运行**：网络通信为 0，不接入任何云端 ASR/LLM/图床服务。
2. **非侵入与合规**：不注入目标进程（不 Hook `SetWindowDisplayAffinity`、不向目标进程加载 DLL）、不修改目标应用程序、不绕过操作系统及应用自身的截屏保护机制、不抢占焦点或强行恢复最小化窗口。
3. **免运维与极致轻量化**：默认无需管理员权限，无需安装 WebView2/Python/FFmpeg/OpenCV/Qt 等第三方运行环境，不创建系统服务；Rust（Edition 2024，`x86_64-pc-windows-msvc`）编译生成单个独立 EXE，Release 开启 LTO 与符号裁剪后体积 `< 10 MB`。
4. **工程解耦与可控性**：采用 `UI 主线程 + WGC 采集线程 + 图像分析线程 + 编码写盘线程` 固定线程模型与有界队列，不引入 `tokio` 等重型异步运行时。

---

## 2. 同类开源与闭源项目调研

### 2.1 开源项目分析

| 项目名称 | 技术栈与核心机制 | 优点 | 局限与不适用原因 |
| :--- | :--- | :--- | :--- |
| **OBS Studio (`libobs-winrt` / `winrt-capture.cpp`)** | C++ / WinRT WGC (`IGraphicsCaptureItemInterop::CreateForWindow`、`Direct3D11CaptureFramePool::CreateFreeThreaded`) + D3D11 纹理管线 + 运行时 `ApiInformation::IsPropertyPresent` 能力检测 | 工业级 WGC 兼容性标杆；正确处理窗口遮挡、尺寸变化重建池、`IsBorderRequired` / `IsCursorCaptureEnabled` / `DirtyRegionMode` 版本降级、设备丢失恢复 | 属于重型音视频录播框架，无课件区域识别、翻页稳定性状态机与文档去重导出 |
| **`windows-capture` (`2.0.1` crate)** | Rust 对 WGC 与 DXGI Duplication 的封装，提供 `GraphicsCaptureApiHandler` 回调与 `StagingTexture` 辅助 | 快速上手，内置 `ApiInformation` 能力检测和 `DirtyRegions` 封装 | **源码审计发现关键瓶颈**：(1) `start_free_threaded` 仍创建 `DispatcherQueueController` 与 `GetMessageW` 泵，未采用 `CreateFreeThreaded`；(2) `Frame::buffer` / `buffer_crop` 每帧新建 `StagingTexture`，无纹理池复用；(3) 无 GPU 端缩放能力，每帧 1080p 需 CPU 读取 8.3 MB；(4) 强绑定 `rayon`、`parking_lot` 与 `Media_*`/`Security_Cryptography` 等多余 WinRT 特性 |
| **`mizorewww/slide-detect`** | Rust + FFmpeg + 灰度 SSIM 流采样 + ROI 裁剪 + 冷却定时器 | 证明了低分辨率灰度 SSIM 对视频讲义切页的高效性，支持自定义 ROI 过滤摄像头/滚动条 | 面向离线视频文件解码，依赖外部 FFmpeg，无实时窗口采集与局部细微变化高分辨率二次核验 |
| **`wudududu/extract-video-ppt` / `MarkShawn2020/video2ppt`** | Python + OpenCV / FFmpeg + RGB 直方图交集/帧差 + PDF 导出 | 实现直观，具备去重与 PDF 合并输出概念 | 依赖 Python + OpenCV + FFmpeg 重型运行时；仅凭全局直方图易漏检同版式单数字/表格变化，且易受鼠标与过渡动画干扰 |
| **`PeterPanSwift/video-to-slides`** | Python + dHash 感知哈希汉明距离 + 均值像素差 + 人脸过滤 | 使用 dHash + 稳定持续时间判定，能过滤部分动态干扰 | 离线视频导向；dHash 仅 `8x8` 结构信息，无法分辨同一模板下的公式局部修改、表格增行与单数字变更 |
| **`itsyujay/video-slide-extractor`** | TypeScript / `OffscreenCanvas` 降采样（`160x90`）+ 分块均值对比 | 零重型视觉库依赖，分块均值思想有效隔离局部摄像头窗口与鼠标微扰 | 仅关注变化检测片段，缺少无损原图回读、三层递进稳定性状态机与会话恢复机制 |
| **`bit-admin/AutoSlides-Extractor` / `foxintheloop/DeckSnag`** | Python/CV + MSE/SSIM/CLIP + PPTX/PDF 导出 | 关注动画过滤与桌面工作流体验 | 引入深度学习模型（CLIP）或重型 Python 打包，无法满足 `< 10 MB` 原生单文件与低空闲 CPU 要求 |

### 2.2 闭源 / 商业软件分析

| 产品名称 | 核心机制与架构特征 | 优势 | 局限与 MeetingCapture 生态位差异 |
| :--- | :--- | :--- | :--- |
| **腾讯会议（精彩时刻 / 元宝笔记）** | 依托会议服务器云端媒体流、ASR 说话人分离、OCR 与多模态大模型切分章节与生成纪要 | 纪要与语义总结能力强，与会议账号体系深度打通 | 强依赖云端与付费/企业权限，存在企业内部涉密会议内容不可上传云端的合规痛点；无法对本地任意非录制会议实现即时无损原图沉淀 |
| **飞书妙记 / Zoom AI Companion / Microsoft Teams Recap** | 服务端录制/音视频流分离 + ASR + PowerPoint Live 语义/结构对齐 | 演讲者对齐与全文检索体验好 | 同样依赖云端录制权限（主持人若未开启录制或跨平台参会则不可用），网络与账号强绑定 |
| **ClassIn** | 教学专用矢量白板指令同步 + 课件云端转码 HTML5/矢量渲染 | 低带宽下板书与课件清晰度极高 | 封闭教学平台方案，不适用于腾讯会议/Teams/Zoom 等通用屏幕共享场景 |
| **Snipaste / ShareX** | 本地 Win32 `BitBlt` / `PrintWindow` / DXGI 抓屏 + 窗口矩形识别 + 贴图/OCR | 本地极速触发、热键与贴图交互流畅、不抢焦点 | **纯手动触发**：无自动翻页检测、无被遮挡窗口后台持续采集、无自动去重与课件会话管理 |
| **商业 Video2PPT 工具** | 离线上传或本地 FFmpeg 解码 + 固定帧率抽帧对比 | 适合已有录屏文件的事后整理 | 事后批处理滞后，且录屏本身带来二次有损压缩与额外磁盘/CPU 占用 |

### 2.3 调研结论与差异化定位

MeetingCapture 填补了**"零网络、本地实时、非侵入、被遮挡可继续、高灵敏且无损"**这一细分空白：
- **优于 Snipaste/ShareX**：全自动三层检测与稳定性状态机，支持目标窗口被其他应用遮挡时通过 WGC 继续采集，且保留完整的会话时间线与三级去重。
- **优于云端 AI 纪要**：0 网络通信，涉密研发评审、内训课程、医疗/金融内部会议均可安全使用，且不依赖主持人开启云录制。
- **优于开源 Python/FFmpeg 工具**：纯 Rust 原生编译，无外部运行时，单 EXE `< 10 MB`，GPU 端裁剪降采样使 1080p 常规分析带宽降低约 **36 倍**。

---

## 3. 关键技术调研与可行性验证

### 3.1 Windows Graphics Capture (WGC) 与 D3D11 底层机制

#### 3.1.1 WGC 绑定方式选型：`windows-capture 2.0.1` vs 直接 `windows` crate

通过对 Cargo 缓存中 `windows-capture 2.0.1` 源码（`src/capture.rs`、`src/graphics_capture_api.rs`、`src/frame.rs`、`src/d3d11.rs`）的逐行审计，得出明确结论：

1. **`windows-capture 2.0.1` 的三大工程局限**：
   - `start_free_threaded` 内部仍然创建 `DispatcherQueueController` 并运行 `GetMessageW`/`DispatchMessageW` 泵，使用 `Direct3D11CaptureFramePool::Create` 而非 `Direct3D11CaptureFramePool::CreateFreeThreaded`，额外引入线程消息循环耦合。
   - `Frame::buffer()` 与 `Frame::buffer_crop()` 每次调用均执行 `StagingTexture::new(...)` 新建 GPU 暂存纹理，无法复用显存对象；且无 GPU 端下采样（如 1080p → `320x180`）接口，若在每帧 4 Hz 分析时读取全分辨率帧，PCIe 读回量高达 `1920*1080*4 ≈ 8.3 MB/帧`（`~33 MB/s`）。
   - 未封装 `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET` 自动设备重建逻辑，且强依赖 `rayon` 与 `Media_*`/`Security_Cryptography` 等非必要 WinRT 特性，不利于 `< 10 MB` Release EXE 控制。
2. **决策：基于 `windows` crate（`0.101.0`，`raw-dylib` 链接模式）直接实现底层 WGC 引擎**：
   - 使用 `IGraphicsCaptureItemInterop::CreateForWindow(hwnd)` 绑定目标窗口（完全封装在 `src/capture/` 内）。
   - 使用 `Direct3D11CaptureFramePool::CreateFreeThreaded` 在独立工作线程接收 `FrameArrived` 事件，无需 `DispatcherQueue` 消息泵。
   - 仅保留核心 WinRT/Win32 特性，消除 `windows-targets` 预编译导入库与 `rayon` 冗余，大幅压缩体积并提升 LTO 收益。

#### 3.1.2 系统版本与 API 能力矩阵（实机 OS：`Windows 10.0.19045 / 22H2`）

**关键发现**：当前开发环境为 `Windows 10 Pro for Workstations 10.0.19045 (22H2)`。在 WGC API 演进史上，**19045 低于 Build 20348**！若无条件调用 `GraphicsCaptureSession::SetIsBorderRequired(false)` 等较新属性，在 Win10 22H2 上会直接触发 `E_NOINTERFACE (0x80004002)` 崩溃。因此必须在会话初始化时通过 `Windows::Foundation::Metadata::ApiInformation::IsPropertyPresent` 进行动态能力探测：

| WGC 属性 / 方法 | 最低支持版本 (Build) | Win10 22H2 (19045) | Win11 21H2+ (22000+) | 运行时探测与降级策略 |
| :--- | :--- | :---: | :---: | :--- |
| `GraphicsCaptureSession::IsSupported()` | Win10 1803 / 1903 (Contract 8) | ✅ 支持 | ✅ 支持 | 不可用时显式提示系统不支持 WGC 并进入错误状态 |
| `Direct3D11CaptureFramePool::CreateFreeThreaded` | Win10 1903 (18362) | ✅ 支持 | ✅ 支持 | 核心依赖，直接用于自由线程采集池 |
| `GraphicsCaptureSession.IsCursorCaptureEnabled` | Win10 2004 (19041) | ✅ 支持 | ✅ 支持 | `ApiInformation::IsPropertyPresent` 为真时默认设为 `false`（关闭光标） |
| `GraphicsCaptureSession.IsBorderRequired` | Win10 2104 Server / Win11 (20348 / 22000) | ❌ **不支持** | ✅ 支持 | 探测为假时跳过设置（保留系统默认黄框，绝不崩溃，并在诊断能力结构中记录） |
| `GraphicsCaptureSession.DirtyRegionMode` & `Frame.DirtyRegions()` | Win11 22H2 / 24H2 SDK 更新 | ❌ 不支持 | ⚠️ 按实际 Build 探测 | 探测支持时启用 `ReportOnly` 辅助判定“零脏区跳过”；不支持时走固定采样节拍 |
| `GraphicsCaptureSession.IncludeSecondaryWindows` | Win11 22H2+ | ❌ 不支持 | ⚠️ 按实际 Build 探测 | 探测支持时设为 `false`，排除目标应用的无关附属弹窗 |
| `GraphicsCaptureSession.MinUpdateInterval` | Win11 24H2 (26100+) | ❌ 不支持 | ⚠️ 24H2+ 支持 | 探测支持时按分析周期设置下限；不支持时在 `FrameArrived` 回调内用单调时钟节流 |

#### 3.1.3 GPU 端裁剪、下采样、纹理复用与 Direct3D 11 / Direct3D 12 双后端

为同时满足 Direct3D 11 与 Direct3D 12 环境下的兼容、性能与可配置需求，采集引擎抽象为统一 `GpuCapturePipeline` 并支持 `Auto` / `Direct3D11` / `Direct3D12` 三种后端模式：

- **Direct3D 11 后端（`D3D11Pipeline`，`Auto` 默认首选）**：
  1. 优先尝试从 `ID3D11Device` 查询 `ID3D11VideoDevice` / `ID3D11VideoContext`。在硬件 GPU（Intel/AMD/NVIDIA）上，通过 `VideoProcessorSetStreamSourceRect`（按 ROI 裁剪）+ `VideoProcessorSetOutputTargetRect` + `VideoProcessorBlt` 将 `BGRA8` 源纹理直接硬件缩放至复用的 `320x180`（或保持 ROI 纵横比的最长边 `<= 320`）`D3D11_USAGE_DEFAULT` RenderTarget 纹理，再拷贝至复用的 `320x180` `StagingTexture` 并 `Map(D3D11_MAP_READ)`。每帧 CPU 读回仅 **~230 KB**（较 1080p 全帧降低 **36 倍**）。必须显式设置全范围 RGB（`0..255`）`D3D11_VIDEO_PROCESSOR_COLOR_SPACE`（`VideoProcessorSetStreamColorSpace` / `VideoProcessorSetOutputColorSpace`），避免部分显卡驱动按限幅 `16..235` 截断。
  2. **WARP / 无 `ID3D11VideoDevice` 回退路径**：若 `QueryInterface::<ID3D11VideoDevice>()` 返回 `E_NOINTERFACE`（如 headless/WARP 软件光栅或受限虚拟显卡），自动降级为 `CopySubresourceRegion` 裁剪 ROI 到复用 `StagingTexture`，再在 CPU 侧执行整数步长 Box Filter 降采样至 `<= 320px`，保证在 CI/测试/无核显环境 100% 可运行。
- **Direct3D 12 后端（`D3D12Pipeline`，基于 `D3D11On12CreateDevice`）**：
  1. 使用 `D3D12CreateDevice`（无硬件适配器时通过 `IDXGIFactory4::EnumWarpAdapter` 回退 WARP）建立原生 `ID3D12Device` 与 `D3D12_COMMAND_LIST_TYPE_DIRECT` 命令队列、命令分配器、命令列表及 `ID3D12Fence` + Win32 事件同步对象。
  2. 通过 `D3D11On12CreateDevice` 将 D3D12 队列包装为 `ID3D11On12Device` 与 `IDirect3DDevice` 喂给 WGC `Direct3D11CaptureFramePool::CreateFreeThreaded`，无需脆弱的跨进程共享句柄即可与 WGC 原生零拷贝/同适配器协同。
  3. 通过 `ID3D11On12Device::CreateWrappedResource` 将 D3D12 默认堆纹理 `latest_full_tex` 暴露给 11on12 进行帧拷贝并刷新至 `D3D12_RESOURCE_STATE_COPY_SOURCE`；随后由原生 D3D12 命令列表调用 `CopyTextureRegion`（带 `D3D12_BOX` ROI 裁剪）拷贝至可复用的 `D3D12_HEAP_TYPE_READBACK` 缓冲区，按 `ID3D12Device::GetCopyableFootprints` 返回的 256 字节对齐 `RowPitch` 剥离填充读取。因 `D3D11On12` 不实现 `ID3D11VideoDevice`，D3D12 后端使用 GPU ROI 裁剪 + 高效整数 Box Filter 降至 `<= 320px`，并在退出或重建前通过 `ID3D12Fence` 等待 GPU 完成以消除悬垂引用。
- **静止帧事件驱动与高分辨率按需读回路径**：WGC `FrameArrived` 在窗口画面静止后停止触发，因此分析线程在 `Stabilizing`/`Transitioning` 状态需配合 `recv_timeout` 单调时钟滴答推进稳定判定，并在 GPU 侧复用保留一份最新整帧 `latest_full_tex`；仅当进入稳定期（或快速连续翻页即将覆盖 `latest_full_tex`）、局部网格微变需要二次核验、或用户触发手动截图时，才使用 `CopySubresourceRegion`（D3D11）或 `CopyTextureRegion`（D3D12）将 ROI 区域拷贝至复用的暂存/回读缓冲区（仅尺寸变化时重分配），严格按 `RowPitch` 逐行剥离行对齐填充字节（Padding），确保无条纹错位。
- **异常与状态恢复**：
  - 窗口尺寸变化：`frame.ContentSize()` 与当前池尺寸不等时先 `drop(frame)`，再 `frame_pool.Recreate(..., 2, new_size)`（双缓冲），避免丢帧或尺寸越界。
  - 窗口最小化：`IsIconic(hwnd)` 为真或 `ContentSize` 连续返回 `(0, 0)`/空帧时，采集状态切换为 `PausedMinimized`，停止分析计时与帧提交；窗口恢复后自动恢复采集，**绝不调用 `ShowWindow` 或抢占焦点**。
  - 窗口关闭/销毁：`GraphicsCaptureItem::Closed` 事件触发后，将句柄状态置为断开，依据应用规则自动查找同进程/同应用的有效会议窗口尝试重连，或提示用户重新选择。
  - 设备丢失/休眠恢复/显示器切换：捕获 `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET` 或 `WM_DISPLAYCHANGE` / `WM_POWERBROADCAST(PBT_APMRESUMEAUTOMATIC)`，销毁旧 D3D11 设备与纹理池并安全重建。

---

### 3.2 会议软件窗口识别与布局特征

首期重点适配腾讯会议，同时为钉钉、飞书、Teams、Zoom 预留统一 `MeetingAppAdapter` 接口：

| 应用 | 主进程名 | 核心窗口类名与框架特征 | 多窗口区分与共享区布局特征 | 截屏保护特性 |
| :--- | :--- | :--- | :--- | :--- |
| **腾讯会议** | `wemeetapp.exe` | `TXGuiFoundation`（自研 DirectUI/Qt 混合） | 存在浮窗小工具、独立聊天窗、主会议窗、独立共享全屏/看共享窗；主会议窗及共享窗通常尺寸较大（`>= 640x360`）、可见且非 `WS_EX_TOOLWINDOW`，顶部有标题栏/会议信息条（约 4%–6% 高度），底部有静音/共享工具栏（约 8%–11% 高度），右侧可能出现参会者缩略图列表或聊天侧栏（约 18%–24% 宽度） | 部分企业安全会议启用 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 或水印；遇到黑帧/纯零帧时**绝不绕过**，应检测并明确提示“受系统或会议应用截屏保护限制” |
| **钉钉** | `DingTalk.exe` | `Chrome_WidgetWin_1` / `StandardFrame` / 音视频独立渲染窗口 | 区分主聊天窗口与独立会议窗口（`DingTalk` 会议子窗口或全屏共享窗口） | 依赖企业加密会议设置 |
| **飞书 / Lark** | `Feishu.exe` / `Lark.exe` | `Chrome_WidgetWin_1`（Electron / CEF） | 存在多个同进程 Chromium 窗口，需结合窗口可见性、最小宽高、标题特征（排除托盘/通知/隐藏渲染窗口）区分 | 支持安全水印与企业防录屏策略 |
| **Microsoft Teams** | `ms-teams.exe` / `Teams.exe` | `Chrome_WidgetWin_1` / WebView2 (`TeamsWebView`) | 新版 `ms-teams.exe` 采用独立会议阶段窗口，主舞台居中，控制栏可位于顶部或底部 | 依赖组织策略 |
| **Zoom** | `Zoom.exe` | `ZPContentViewWndClass`（主会议画布）、`ConfMultiTabFrame` | 共享内容区独立类名明显，顶部/底部悬浮条动态显隐，右侧视频栏可折叠 | 支持水印与部分 DRM/系统保护 |

**窗口识别工程策略**：通过 `EnumWindows` 遍历顶级窗口，过滤不可见/面积过小（`< 320x240`）/纯工具窗口，调用 `GetWindowThreadProcessId` + `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `QueryFullProcessImageNameW` + `GetProcessTimes` 记录 `(exe_path, pid, process_start_time, hwnd, class_name, title, rect, is_iconic)`。**不单纯依赖窗口标题**（会议标题常随议题或参会者变化），以 `(exe_name, class_name, 适配器评分)` 为核心依据；多候选无法唯一区分时交由用户确认，并在目标窗口销毁重建时按同 `exe_path`（优先同 `pid` 与启动时间，其次新进程）自动重连。

---

### 3.3 三级区域识别、三层变化检测与三级去重算法设计

#### 3.3.1 三级 PPT 共享区域识别（归一化坐标 `[0.0, 1.0]^4` 存储）
1. **Tier 1 — 应用布局规则识别**：由 `MeetingAppAdapter` 根据窗口宽高、经典布局比例扣除顶部标题栏/状态栏、底部控制栏及可识别的右侧参会者视频条/聊天栏，给出候选主内容区及置信度。
2. **Tier 2 — 通用图像特征识别**：在低分辨率下采样图上执行：(a) 水平与垂直 Sobel/梯度投影寻找持久 UI 分割线；(b) 黑边/深灰信箱留白（Letterbox/Pillarbox）检测；(c) 最大稳定矩形轮廓提取，参考 `16:9` / `4:3` / `16:10` 比例加权但不强制死裁切；(d) 多帧边界稳定性校验（连续多帧边界一致才更新自动 ROI），避免瞬态弹窗触发 ROI 剧烈跳变。**绝不擅自裁剪或遮挡课件文字、角标与水印**。
3. **Tier 3 — 手动框选记忆**：用户在半透明全屏/窗口覆盖层框选区域后，转为相对窗口客户区的归一化坐标 `(x, y, w, h)` 持久化至配置/会话，在窗口缩放或跨 DPI 移动时按实时 `ContentSize` 重算像素框，并保留一键“重置为自动识别”按钮。

#### 3.3.2 三层变化检测与单调时钟稳定性状态机
- **Layer 1（全局低分辨率灰度分析，`<= 320x180`）**：
  - 均值绝对差 `MAD`、超阈值变化像素面积比例 `ChangedAreaRatio`、64-bit 离散余弦感知哈希 `pHash` 汉明距离 `Hamming(pHash)`、简化结构相似度 `1 - SSIM`。
  - 先过滤黑屏/纯色加载帧（亮度均值极低且方差接近 0）与截屏保护纯黑帧。
- **Layer 2（`16x9` 网格分块局部变化 + 高分辨率按需二次核验）**：
  - 将低分灰度图划分为 `16x9 = 144` 个块，计算每块 `MAD` 与局部最大差值。即使全局 `MAD` 很小（例如幻灯片中仅 1 个数字、公式符号、表格增删一行、图表局部刷新或分步动画出现新条目），只要命中少量网格块超阈值（如高敏感模式 1 块、智能模式 1–2 块）且持续存在，即触发**高分辨率 ROI 局部二次比较**（避开鼠标位置与小抖动），精准捕获“微变真翻页/分步展示”而不遗漏。
- **Layer 3（单调时钟 `Instant` 稳定性状态机）**：
  - 状态：`Idle` → `Transitioning` → `Stabilizing` → `Captured`（或 `DynamicVideo` / `PausedMinimized` / `ProtectedBlack` / `Error`）。
  - 稳定性条件：连续采样帧之间变化低于静止阈值，且累计稳定时长达到 `stability_wait_ms`（默认 `800 ms`，可配 `300–3000 ms`），同时至少跨越 2 个有效分析帧。
  - **干扰过滤**：
    - 鼠标/激光笔微移：极小连通块快速往复且在短窗口内无稳定新内容保留，自动忽略。
    - 翻页过渡动画/临时提示框/悬浮工具栏：未在稳定窗口内停留或随后恢复原帧（通过与 `last_confirmed_slide` 比对），不触发保存。
    - 持续视频播放/连续动画：连续变化超过 `dynamic_video_threshold`（如连续 `>= 2.5s` 帧间持续高变化）转入 `DynamicVideo` 状态，暂停自动截图并通知 UI 显示“动态内容”，待画面重新静止超过稳定窗口后再恢复捕获。
    - 快速连续翻页：支持有界候选帧缓存（默认最多 `3` 帧或总字节 `<= 32 MB`），确保前页刚稳定即翻到下一页时不错过前页，队列超限时优先丢弃过期普通分析帧，严格保护已确认待写盘的候选页面。

#### 3.3.3 三级去重策略
1. **Level 1（精确像素哈希）**：对归一化裁剪后的高分辨率 RGB/BGRA 像素流计算 `BLAKE3` 摘要，完全一致直接跳过（手动截图可配置绕过）。
2. **Level 2（感知结构相似 + 局部文本/数字变化保护）**：基于 `pHash` 汉明距离、全局 `SSIM` 与 `16x9` 局部块最大差异联合判断。仅当全局极度相似 **且** 任意局部块的高分辨率差异也低于细节阈值时，才判为视觉重复；**若存在局部文字/数字/表格差异，强制保留不误去重**。
3. **Level 3（会话级历史回溯时间线）**：与本会话已保存的全部历史幻灯片索引表对比；若演讲者回翻到之前已讲过的第 N 页（`Level 1` 或 `Level 2` 命中历史页），不重复生成新 PNG 文件，而是在 `session.json` 中为该页追加一条 `reappearance` 时间线记录（记录再次出现时间戳与序号），UI 与导出可感知“复用复现”。

---

### 3.4 原生 Win32 界面与无损 PDF 导出

1. **零焦点悬浮吸附控制条**：
   - 使用独立顶级 Win32 工具窗口：`WS_POPUP` + `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`。
   - 调用 `SetWindowDisplayAffinity(bar_hwnd, WDA_EXCLUDEFROMCAPTURE)`（在 Win10 2004+ / Win11 有效）确保控制条自身不进入会议采集画面。
   - 使用 `SetWinEventHook`（`EVENT_OBJECT_LOCATIONCHANGE`, `EVENT_SYSTEM_MINIMIZESTART`, `EVENT_SYSTEM_MINIMIZEEND`, `EVENT_OBJECT_DESTROY`, `EVENT_SYSTEM_FOREGROUND`）+ `SetWindowPos(..., SWP_NOACTIVATE)` 跟随目标窗口；必须过滤 `hwnd == target_hwnd` 且使用 `WINEVENT_SKIPOWNPROCESS` + 防重入标志防止事件自激死循环。
   - **Per-Monitor V2 DPI 感知**：通过应用程序清单声明 `<dpiAwareness>PerMonitorV2</dpiAwareness>`，监听 `WM_DPICHANGED` 并使用 `GetDpiForWindow` 动态换算字体、按钮间距与坐标。
   - 目标窗口失焦到后台时可自动隐藏（用户可配），但后台 WGC 采集持续运行。
2. **历史截图管理界面（虚拟列表 + 字节预算缩略图）**：
   - 使用 Win32 Common Controls `SysListView32` 配合 `LVS_OWNERDATA` 虚拟列表模式，支持数百上千页秒开与零内存膨胀。
   - 响应 `LVN_GETDISPINFO` 与 `LVN_ODCACHEHINT`，由按需缩略图 LRU 缓存（默认字节预算 `64 MB`）在后台解码/读取 `thumbnails/*.png`（或按需生成缩略图）并刷新可见项。
3. **无损 PDF 导出（`lopdf`）**：
   - 每张 PNG 读取原始宽高 `(w_px, h_px)`，剥离透明通道转为紧凑 `DeviceRGB`（8-bit），使用 `flate2`（纯 Rust `miniz_oxide` `ZlibEncoder`）压缩后写入 PDF Image XObject（`/Filter /FlateDecode`），**绝不使用 JPEG `DCTDecode` 二次有损压缩**。
   - PDF 页面尺寸按课件原始像素宽高比映射（例如以 `72 pt/in` 基准或将宽度/高度换算为保持 `w_px : h_px` 精确一致的 `MediaBox [0 0 pt_w pt_h]`，或可选 A4 居中自适应模式但默认“原始宽高比”），以 `q pt_w 0 0 pt_h 0 0 cm /ImX Do Q` 无损绘制。

---

## 4. 技术选型与 Release 体积预算（目标 `< 10 MB`）

| 依赖 Crate | 选定版本 | 许可证 | 用途 | 体积与特征裁剪策略 |
| :--- | :--- | :--- | :--- | :--- |
| `windows` | `0.101.0` | MIT OR Apache-2.0 | WGC、D3D11、D3D12、D3D11On12、DXGI、Win32 UI、Tray、Hook、DPI | 仅启用精确需要的子特性，采用 `raw-dylib` 避免静态导入库膨胀 |
| `crossbeam-channel` | `0.5.17` | MIT OR Apache-2.0 | 线程间有界通信与退避丢帧 | 零异步运行时依赖 |
| `image` | `0.25.10` | MIT OR Apache-2.0 | PNG 解编码、缩略图缩放、测试图像加载 | `default-features = false, features = ["png", "bmp"]`（剔除 avif/exr/webp/tiff/rayon，减少 > 3 MB 体积） |
| `flate2` | `1.1.11` | MIT OR Apache-2.0 | PDF `FlateDecode` 无损流压缩 | `default-features = false, features = ["rust_backend"]` |
| `lopdf` | `0.48.0` | MIT | 轻量无损 PDF 组装导出 | `default-features = false, features = ["chrono-clock"]`（剔除 `tokio`/`rayon`/`font_embedding`） |
| `blake3` | `1.8.9` | CC0-1.0 / Apache-2.0 | 一级精确像素哈希去重 | 默认纯 Rust + 运行时 SIMD |
| `serde` / `serde_json` / `toml` | `1.0.230` / `1.0.157` / `1.2.3` | MIT OR Apache-2.0 | `config.toml` 与 `session.json` 持久化 | 仅启用 `derive` / `std` |
| `tracing` / `tracing-subscriber` / `tracing-appender` | `0.1.44` / `0.3.23` / `0.2.5` | MIT | 本地滚动日志与性能诊断 | 关闭 regex/json 重特性 |
| `thiserror` | `2.0.21` | MIT OR Apache-2.0 | 结构化错误类型定义 | 零运行时开销 |
| `chrono` | `0.4.45` | MIT OR Apache-2.0 | 本地时间戳格式化与会话目录命名 | `default-features = false, features = ["clock", "std"]` |
| `winres` *(build)* | `0.1.12` | MIT | 嵌入应用图标、版本信息与 Per-Monitor V2 + ComCtl32 v6 清单 | 仅构建期使用 |
| `criterion` *(dev)* | `0.8.2` | Apache-2.0 OR MIT | 算法与端到端微基准测试 | 仅 `dev-dependencies` |

Release 配置采用 `opt-level = "s"`（或 `"z"` / `3` 实测对比，保证视觉热点循环矢量化且体积 `< 10 MB`）、`lto = "fat"`、`codegen-units = 1`、`strip = "symbols"`、`panic = "unwind"`（确保清理 Drop 与异常捕获安全）。预估最终独立 x64 EXE 体积在 **3.5 MB – 6.5 MB** 区间，远低于 10 MB 上限。

---

## 5. 主要技术风险与缓解措施

| 风险项 | 影响 | 缓解措施 |
| :--- | :--- | :--- |
| **Win10 22H2 (19045) 调用 Win11 专属 WGC 属性** | `E_NOINTERFACE` 导致采集会话创建失败 | 启动前统一使用 `ApiInformation::IsPropertyPresent` 填充 `WgcCapabilities`，仅调用当前 OS 支持的属性 |
| **多显卡 (Intel 核显 + NVIDIA 独显) 跨适配器纹理访问** | `CreateTexture2D` / `CopyResource` 返回 `E_INVALIDARG` 或黑帧 | 若目标窗口跨适配器或设备重置，捕获 `DXGI_ERROR_DEVICE_REMOVED` / `E_INVALIDARG` 并按 `EnumAdapters1` 或默认硬件适配器重建 D3D11 设备与帧池 |
| **会议软件启用 `SetWindowDisplayAffinity` 防截屏** | 采集到全黑图像 | 不绕过保护；在分析前检测连续纯黑零字节帧状态并上报 `ProtectedBlack`，托盘与悬浮条明确提示用户 |
| **腾讯会议多同名/同类名窗口误绑定** | 采集到悬浮小窗或聊天副窗而非共享舞台 | 适配器结合面积阈值、扩展样式（排除 `WS_EX_TOOLWINDOW`）、窗口层次与可见性打分；多高分候选时弹窗请用户确认 |
| **`SetWinEventHook` 移动悬浮条引发自激循环** | UI 卡顿或 CPU 飙升 | 设置 `WINEVENT_SKIPOWNPROCESS`、精确校验 `hwnd == target_hwnd`、去抖重定位并加可重入守卫 |
| **混合 DPI 多显示器（100%–200%）坐标错位** | 手动 ROI 框选错位、悬浮条偏移 | 所有 ROI 以窗口相对归一化 `[0.0, 1.0]` 存储；物理坐标与逻辑像素转换全部基于 `GetDpiForWindow(hwnd)` 与 `MonitorFromWindow` |
| **8 小时长时间运行 / 休眠恢复内存泄漏或句柄泄漏** | 内存突破 200 MB、文件句柄耗尽 | 严格复用 GPU/CPU 帧缓冲，有界队列满时丢弃过期分析帧，缩略图缓存强行限制字节上限，监听系统休眠恢复事件重建采集 |
