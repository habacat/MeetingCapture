# 在 Windows 上构建和测试

准备 Rust 的 `x86_64-pc-windows-msvc` 工具链、Visual Studio 的 C++ 桌面开发工具和 Windows SDK。项目使用 Rust 2024，`Cargo.toml` 声明最低版本 1.88。首次构建需要下载锁文件中的依赖。

在项目根目录打开 PowerShell。调试时先指定独立数据目录，避免改动正式配置和会议记录。

```powershell
$env:MEETING_CAPTURE_DATA_DIR = Join-Path $PWD 'target\dev-data'
cargo run --locked
```

可以把 `MEETING_CAPTURE_INITIAL_TAB` 设成 `gallery` 或 `settings`，直接进入对应页面。退出后关闭这个 PowerShell 窗口即可还原环境。

## 日常检查

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --no-fail-fast -- --test-threads=1
```

窗口测试会创建自己的演示窗口。建议使用已解锁的 Windows 桌面，串行运行，避免多个窗口测试争用焦点。部分隔离桌面不能提供实时 WGC 帧，查看详细输出后再判断覆盖范围。

单独检查悬浮窗可以运行 `cargo test --locked --lib floating_bar -- --test-threads=1`。这些测试会检查实际窗口的透明度、远控显示开关、模式切换、最小化恢复，以及工作台菜单的设置保存行为。

在已解锁的本地桌面运行 `cargo test --locked --test wgc_window_smoke floating_bar_remote_visibility -- --nocapture`，可以对照桌面和目标窗口两种采集方式。测试在自建窗口上叠放指定颜色的悬浮窗，检查桌面中的一个采样点，再检查 WGC 得到的目标窗口图像。它不能代替实际的远控客户端联调。

用 `cargo test --locked --test wgc_window_smoke capture_pacing_during_motion_and_rest -- --nocapture` 复查窗口拖动时的开销。输出中的 `acquired` 是取出的帧数，`copies` 是程序提交的高清复制次数，`analyzed` 是实际分析帧数，`poll_us` 是调用轮询函数的累计微秒数。对照前后版本时，保持分辨率和电源模式一致，等其他编译和测试结束后再跑。

下面四项依赖本机设备或桌面环境，默认跳过。第一项只初始化默认输出和麦克风，不启动采集。第二项播放程序生成的静音文件。第三项使用 DX12 离屏渲染模拟数据，把截图写到 `target\ui-review`。第四项需要可用的系统托盘和窗口采集环境，会用自建窗口检查后台翻页与手动截图。

```powershell
cargo test --locked --lib initialize_devices_without_recording -- --ignored --nocapture
cargo test --locked --lib play_generated_silence_from_slide_marker -- --ignored
cargo test --locked --lib render_review -- --ignored
cargo test --locked --lib background_capture_continues -- --ignored --nocapture
```

要一次跑完上述检查和全部集成测试，可以执行下面的命令。查看输出时确认实时窗口测试列出了实际使用的显卡后端。

```powershell
cargo test --locked --no-fail-fast -- --test-threads=1 --include-ignored --nocapture
```

需要比较图像处理性能时，运行 `cargo bench --locked --bench vision_pipeline`。比较前后版本时保持硬件、电源状态和样本一致。

## 打包

```powershell
.\scripts\package_release.ps1
```

默认需要能从 `PATH` 找到 UPX。想保留未压缩的程序，用 `.\scripts\package_release.ps1 -SkipUpx`。两种方式都会调用 `cargo build --release --locked`。

- `target\release\meeting_capture.exe` 是 Cargo 生成的原生程序。
- `dist\meeting_capture.exe` 是通过打包检查后交付的版本。脚本先在同目录验证候选文件，最后才替换旧版。
- 脚本在编译时用 `--remap-path-prefix` 隐去用户目录和源码目录，再检查未压缩程序是否仍含这些本地路径。压缩包还原后也可能读到编译路径，因此要在压缩前检查。
- 脚本检查图标、清单、指定的网络 DLL 导入项，并使用临时数据目录隐藏启动，等待工作台初始化完成的日志。压缩时还检查 UPX 完整性和包大小。静态导入检查只覆盖列出的 DLL，不能代替运行时网络审计。

如果提示无法替换文件，先从托盘退出旧版本。只关主窗口，程序可能仍在运行。
