# MeetingCapture 第三方开源依赖与许可证说明 (`THIRD_PARTY_LICENSES.md`)

本文档基于仓库根目录锁定的 `Cargo.lock` 以及 `cargo metadata --format-version 1 --locked`（含 `--filter-platform x86_64-pc-windows-msvc` 目标平台过滤）生成，完整列出了 **MeetingCapture**（`meeting-capture v0.1.1`，主项目许可证：`MIT`）所引入的全部直接依赖与传递依赖 Crate、精确锁定版本及 SPDX 许可证标识。

---

## 1. 合规性与架构约束审计结论

1. **零 GPL / AGPL / MPL / LGPL 传染性许可证**：
   - 在 Windows Release 编译目标 `x86_64-pc-windows-msvc` 下实际参与构建与链接的 **276 个**外部 Crate 均使用纯宽松开源许可证（`MIT`、`Apache-2.0`、`BSD-2-Clause`、`BSD-3-Clause`、`Zlib`、`CC0-1.0`、`0BSD`、`Unlicense`、`Unicode-3.0`、`ISC` 等）。
2. **零网络通信与零浏览器运行环境**：
   - 依赖图中不包含任何网络客户端、HTTP/WebSocket/TLS/Socket 运行时框架（无 `tokio`、`hyper`、`reqwest`、`ureq`、`rustls`、`openssl`、`curl` 等），PE 导入表验证 **0 网络 DLL**。
   - 不包含任何嵌入式浏览器或重量级 C++ 框架（无 WebView2、Qt、Electron、OpenCV、FFmpeg）；现代原生 GPU 界面基于纯 Rust `eframe 0.33.3` + `wgpu 27.0.1`（仅启用 `dx12` + `wgsl` 后端）。
   - `resvg 0.50.0`（`default-features = false`）与 `ico 0.6.0` 仅作为 `[build-dependencies]` 在编译期把 `assets/app.svg` 栅格化为 7 档 ICO 与 `64×64` RGBA 图标，**不进入运行期逻辑**。

### 按 SPDX 许可证汇总统计（`x86_64-pc-windows-msvc` 活跃编译依赖 = 276 个）

| SPDX 许可证表达式 | Crate 数量 |
| :--- | :---: |
| `MIT OR Apache-2.0` | 148 |
| `MIT` | 28 |
| `Apache-2.0 OR MIT` | 21 |
| `Unicode-3.0` | 18 |
| `MIT/Apache-2.0` | 10 |
| `Apache-2.0` | 8 |
| `Unlicense OR MIT` | 5 |
| `BSD-3-Clause` | 4 |
| `MIT OR Apache-2.0 OR Zlib` | 4 |
| `Zlib OR Apache-2.0 OR MIT` | 3 |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 3 |
| `MIT OR Zlib OR Apache-2.0` | 2 |
| `Zlib` | 2 |
| `BSD-3-Clause OR Apache-2.0` | 2 |
| `Apache-2.0/MIT` | 2 |
| `BSD-2-Clause OR Apache-2.0 OR MIT` | 2 |
| `BSL-1.0` | 2 |
| `Unlicense/MIT` | 2 |
| `ISC` | 1 |
| `BSD-2-Clause` | 1 |
| `0BSD OR MIT OR Apache-2.0` | 1 |
| `CC0-1.0 OR MIT-0 OR Apache-2.0` | 1 |
| `BSD-3-Clause/MIT` | 1 |
| `CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception` | 1 |
| `Apache-2.0 AND MIT` | 1 |
| `CC0-1.0` | 1 |
| `(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0` | 1 |
| `(Apache-2.0 OR MIT) AND BSD-3-Clause` | 1 |

---

## 2. 直接依赖清单（`Cargo.toml`）

| Crate | 锁定版本 | 依赖类型 | SPDX 许可证 | 在项目中的用途 |
| :--- | :--- | :--- | :--- | :--- |
| `blake3` | `1.8.9` | 运行时 (`dependencies`) | `CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception` | Level 1 幻灯片精确像素摘要与去重哈希 |
| `chrono` | `0.4.45` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 会话目录时间戳、UTC 时间与 `reappearances` 时间线 |
| `crossbeam-channel` | `0.5.17` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 4 线程固定架构有界消息通道与背压控制 |
| `eframe` | `0.33.3` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 纯 Rust GPU 加速现代原生桌面工作台界面（`wgpu` + `default_fonts`，无浏览器运行时） |
| `wgpu` | `27.0.1` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 现代界面底层 GPU 渲染后端（精准启用 Windows `dx12` + `wgsl`，`MemoryHints::MemoryUsage`） |
| `flate2` | `1.1.11` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 无损 PDF `FlateDecode`（Zlib）流压缩 |
| `image` | `0.25.10` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 无损 PNG 编解码、缩略图生成（`png`, `bmp` 特性） |
| `png` | `0.18.1` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 导出时逐行读取和校验 PNG |
| `lopdf` | `0.48.0` | 运行时 (`dependencies`) | `MIT` | 本地 PDF 1.4 文档生成与自动化测试解析校验 |
| `serde` | `1.0.230` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 配置、会话清单与共享数据结构序列化/反序列化 |
| `serde_json` | `1.0.157` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | `session.json` 原子读写 |
| `thiserror` | `2.0.21` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | 统一错误类型 `MeetingCaptureError` 派生 |
| `toml` | `1.2.3+spec-1.1.0` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | `config.toml` 配置读写与校验 |
| `tracing` | `0.1.44` | 运行时 (`dependencies`) | `MIT` | 结构化诊断日志事件记录 |
| `tracing-appender` | `0.2.5` | 运行时 (`dependencies`) | `MIT` | 按天滚动写入本地 `logs/meeting_capture.log` |
| `tracing-subscriber` | `0.3.23` | 运行时 (`dependencies`) | `MIT` | 本地日志格式化与环境变量级别过滤（`EnvFilter`） |
| `windows` | `0.101.0` | 运行时 (`dependencies`) | `MIT OR Apache-2.0` | Win32 托盘/悬浮条/热键、WGC、Direct3D 11、Direct3D 12 (`D3D11On12`)、DXGI、DWM、HiDPI 与进程采样 API 绑定 |
| `resvg` | `0.50.0` | 构建时 (`build-dependencies`) | `Apache-2.0 OR MIT` | 在 `build.rs` 中将 `assets/app.svg` 栅格化为 7 档多分辨率图像（`default-features = false`，不进入运行期逻辑） |
| `ico` | `0.6.0` | 构建时 (`build-dependencies`) | `MIT` | 在 `build.rs` 中将多分辨率位图/PNG 封装为标准 Windows `.ico` 容器（不进入运行期逻辑） |
| `winres` | `0.1.12` | 构建时 (`build-dependencies`) | `MIT` | 在 `build.rs` 中调用 `rc.exe` 嵌入生成的 ICO 图标与 DPI/Common Controls 清单（不进入运行期逻辑） |
| `criterion` | `0.8.2` | 开发/基准 (`dev-dependencies`) | `Apache-2.0 OR MIT` | 微基准测试框架（不打入 `meeting_capture.exe` Release 二进制） |

---

## 3. `Cargo.lock` 全部第三方 Crate 完整清单（410 项）

| Crate | 锁定版本 | 依赖层级 | 目标作用域 | SPDX 许可证 |
| :--- | :--- | :--- | :--- | :--- |
| `ab_glyph` | `0.2.32` | transitive | Windows MSVC | `Apache-2.0` |
| `ab_glyph_rasterizer` | `0.1.10` | transitive | Windows MSVC | `Apache-2.0` |
| `adler2` | `2.0.1` | transitive | Windows MSVC | `0BSD OR MIT OR Apache-2.0` |
| `aes` | `0.9.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `ahash` | `0.8.17` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `aho-corasick` | `1.1.5` | transitive | Windows MSVC | `Unlicense OR MIT` |
| `alloca` | `0.4.0` | transitive | Windows MSVC | `MIT` |
| `alloc-no-stdlib` | `2.0.4` | transitive | Windows MSVC | `BSD-3-Clause` |
| `alloc-stdlib` | `0.2.4` | transitive | Windows MSVC | `BSD-3-Clause` |
| `android_system_properties` | `0.1.7` | transitive | Other Target | `MIT OR Apache-2.0` |
| `android-activity` | `0.6.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `android-properties` | `0.2.2` | transitive | Other Target | `MIT` |
| `anes` | `0.1.6` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `anstyle` | `1.0.15` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `arboard` | `3.7.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `arrayref` | `0.3.9` | transitive | Windows MSVC | `BSD-2-Clause` |
| `arrayvec` | `0.7.9` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `atomic-waker` | `1.1.2` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `autocfg` | `1.5.1` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `bitflags` | `1.3.2` | transitive | Other Target | `MIT/Apache-2.0` |
| `bitflags` | `2.13.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `bit-set` | `0.8.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `bit-vec` | `0.8.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `blake3` | `1.8.9` | direct-runtime | Windows MSVC | `CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception` |
| `block2` | `0.5.1` | transitive | Other Target | `MIT` |
| `block-buffer` | `0.12.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `block-padding` | `0.4.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `brotli-decompressor` | `5.0.3` | transitive | Windows MSVC | `BSD-3-Clause/MIT` |
| `bumpalo` | `3.20.4` | transitive | Other Target | `MIT OR Apache-2.0` |
| `bytemuck` | `1.25.2` | transitive | Windows MSVC | `Zlib OR Apache-2.0 OR MIT` |
| `bytemuck_derive` | `1.12.1` | transitive | Windows MSVC | `Zlib OR Apache-2.0 OR MIT` |
| `byteorder` | `1.5.1` | transitive | Windows MSVC | `Unlicense OR MIT` |
| `byteorder-lite` | `0.1.0` | transitive | Windows MSVC | `Unlicense OR MIT` |
| `bytes` | `1.12.2` | transitive | Other Target | `MIT` |
| `calloop` | `0.13.0` | transitive | Other Target | `MIT` |
| `calloop` | `0.14.5` | transitive | Other Target | `MIT` |
| `calloop-wayland-source` | `0.4.2` | transitive | Other Target | `MIT` |
| `cast` | `0.3.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `cbc` | `0.2.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `cc` | `1.13.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `cfg_aliases` | `0.2.2` | transitive | Windows MSVC | `MIT` |
| `cfg-if` | `1.0.5` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `chrono` | `0.4.45` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `ciborium` | `0.2.2` | transitive | Windows MSVC | `Apache-2.0` |
| `ciborium-io` | `0.2.2` | transitive | Windows MSVC | `Apache-2.0` |
| `ciborium-ll` | `0.2.2` | transitive | Windows MSVC | `Apache-2.0` |
| `cipher` | `0.5.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `clap` | `4.6.10` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `clap_builder` | `4.6.10` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `clap_lex` | `1.1.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `clipboard-win` | `5.5.0` | transitive | Windows MSVC | `BSL-1.0` |
| `codespan-reporting` | `0.12.0` | transitive | Windows MSVC | `Apache-2.0` |
| `combine` | `4.6.10` | transitive | Other Target | `MIT` |
| `concurrent-queue` | `2.5.0` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `constant_time_eq` | `0.6.2` | transitive | Windows MSVC | `CC0-1.0 OR MIT-0 OR Apache-2.0` |
| `const-oid` | `0.10.3` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `core_detect` | `1.0.0` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `core-foundation` | `0.9.4` | transitive | Other Target | `MIT OR Apache-2.0` |
| `core-foundation-sys` | `0.8.7` | transitive | Other Target | `MIT OR Apache-2.0` |
| `core-graphics` | `0.23.2` | transitive | Other Target | `MIT OR Apache-2.0` |
| `core-graphics-types` | `0.1.3` | transitive | Other Target | `MIT OR Apache-2.0` |
| `cpubits` | `0.1.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `cpufeatures` | `0.3.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `crc32fast` | `1.5.6` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `criterion` | `0.8.2` | direct-dev | Windows MSVC | `Apache-2.0 OR MIT` |
| `criterion-plot` | `0.8.2` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `crossbeam-channel` | `0.5.17` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `crossbeam-utils` | `0.8.23` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `crunchy` | `0.2.4` | transitive | Other Target | `MIT` |
| `crypto-common` | `0.2.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `cursor-icon` | `1.2.0` | transitive | Windows MSVC | `MIT OR Apache-2.0 OR Zlib` |
| `data-url` | `0.3.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `deranged` | `0.5.9` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `digest` | `0.11.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `dispatch` | `0.2.0` | transitive | Other Target | `MIT` |
| `dispatch2` | `0.3.1` | transitive | Other Target | `Zlib OR Apache-2.0 OR MIT` |
| `displaydoc` | `0.2.7` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `dlib` | `0.5.3` | transitive | Other Target | `MIT` |
| `document-features` | `0.2.12` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `downcast-rs` | `1.2.1` | transitive | Other Target | `MIT/Apache-2.0` |
| `dpi` | `0.1.2` | transitive | Windows MSVC | `Apache-2.0 AND MIT` |
| `ecb` | `0.2.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `ecolor` | `0.33.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `eframe` | `0.33.3` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `egui` | `0.33.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `egui-wgpu` | `0.33.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `egui-winit` | `0.33.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `either` | `1.19.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `emath` | `0.33.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `encoding_rs` | `0.8.44` | transitive | Windows MSVC | `(Apache-2.0 OR MIT) AND BSD-3-Clause` |
| `epaint` | `0.33.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `epaint_default_fonts` | `0.33.3` | transitive | Windows MSVC | `(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0` |
| `equivalent` | `1.0.3` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `errno` | `0.3.15` | transitive | Other Target | `MIT OR Apache-2.0` |
| `error-code` | `3.4.0` | transitive | Windows MSVC | `BSL-1.0` |
| `euclid` | `0.22.14` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `fax` | `0.2.7` | transitive | Windows MSVC | `MIT` |
| `fdeflate` | `0.3.7` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `find-msvc-tools` | `0.1.17` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `flate2` | `1.1.11` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `float-cmp` | `0.9.0` | transitive | Windows MSVC | `MIT` |
| `foldhash` | `0.2.0` | transitive | Windows MSVC | `Zlib` |
| `foreign-types` | `0.5.0` | transitive | Other Target | `MIT/Apache-2.0` |
| `foreign-types-macros` | `0.2.4` | transitive | Other Target | `MIT/Apache-2.0` |
| `foreign-types-shared` | `0.3.1` | transitive | Other Target | `MIT/Apache-2.0` |
| `form_urlencoded` | `1.2.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `futures-core` | `0.3.34` | transitive | Other Target | `MIT OR Apache-2.0` |
| `futures-task` | `0.3.34` | transitive | Other Target | `MIT OR Apache-2.0` |
| `futures-util` | `0.3.34` | transitive | Other Target | `MIT OR Apache-2.0` |
| `gethostname` | `1.1.0` | transitive | Other Target | `Apache-2.0` |
| `getrandom` | `0.4.4` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `gpu-allocator` | `0.27.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `half` | `2.7.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `hashbrown` | `0.16.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `hashbrown` | `0.17.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `hermit-abi` | `0.5.3` | transitive | Other Target | `MIT OR Apache-2.0` |
| `hexf-parse` | `0.2.1` | transitive | Windows MSVC | `CC0-1.0` |
| `hybrid-array` | `0.4.16` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `iana-time-zone` | `0.1.65` | transitive | Other Target | `MIT OR Apache-2.0` |
| `iana-time-zone-haiku` | `0.1.2` | transitive | Other Target | `MIT OR Apache-2.0` |
| `ico` | `0.6.0` | direct-build | Windows MSVC | `MIT` |
| `icu_collections` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `icu_locale_core` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `icu_normalizer` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `icu_normalizer_data` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `icu_properties` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `icu_properties_data` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `icu_provider` | `2.4.0` | transitive | Windows MSVC | `Unicode-3.0` |
| `idna` | `1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `idna_adapter` | `1.2.2` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `image` | `0.25.10` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `imagesize` | `0.15.0` | transitive | Windows MSVC | `MIT` |
| `indexmap` | `2.14.2` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `inout` | `0.2.6` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `itertools` | `0.13.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `itoa` | `1.0.19` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `jni` | `0.22.4` | transitive | Other Target | `MIT OR Apache-2.0` |
| `jni-macros` | `0.22.4` | transitive | Other Target | `MIT OR Apache-2.0` |
| `jni-sys` | `0.3.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `jni-sys` | `0.4.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `jni-sys-macros` | `0.4.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `jobserver` | `0.1.35` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `js-sys` | `0.3.107` | transitive | Other Target | `MIT OR Apache-2.0` |
| `kurbo` | `0.13.1` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `lazy_static` | `1.5.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `libc` | `0.2.191` | transitive | Other Target | `MIT OR Apache-2.0` |
| `libloading` | `0.8.9` | transitive | Windows MSVC | `ISC` |
| `libm` | `0.2.16` | transitive | Windows MSVC | `MIT` |
| `libredox` | `0.1.25` | transitive | Other Target | `MIT` |
| `linux-raw-sys` | `0.12.1` | transitive | Other Target | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` |
| `linux-raw-sys` | `0.4.15` | transitive | Other Target | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` |
| `litemap` | `0.8.3` | transitive | Windows MSVC | `Unicode-3.0` |
| `litrs` | `1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `lock_api` | `0.4.14` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `log` | `0.4.35` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `lopdf` | `0.48.0` | direct-runtime | Windows MSVC | `MIT` |
| `matchers` | `0.2.0` | transitive | Windows MSVC | `MIT` |
| `md-5` | `0.11.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `memchr` | `2.8.4` | transitive | Windows MSVC | `Unlicense OR MIT` |
| `memmap2` | `0.9.12` | transitive | Other Target | `MIT OR Apache-2.0` |
| `miniz_oxide` | `0.8.9` | transitive | Windows MSVC | `MIT OR Zlib OR Apache-2.0` |
| `miniz_oxide` | `0.9.1` | transitive | Windows MSVC | `MIT OR Zlib OR Apache-2.0` |
| `moxcms` | `0.8.1` | transitive | Windows MSVC | `BSD-3-Clause OR Apache-2.0` |
| `multiversion_no_op` | `1.0.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `naga` | `27.0.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `ndk` | `0.9.0` | transitive | Other Target | `MIT OR Apache-2.0` |
| `ndk-context` | `0.1.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `ndk-sys` | `0.6.0+11769913` | transitive | Other Target | `MIT OR Apache-2.0` |
| `nohash-hasher` | `0.2.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `nom` | `8.0.0` | transitive | Windows MSVC | `MIT` |
| `nu-ansi-term` | `0.50.3` | transitive | Windows MSVC | `MIT` |
| `num_enum` | `0.7.6` | transitive | Other Target | `BSD-3-Clause OR MIT OR Apache-2.0` |
| `num_enum_derive` | `0.7.6` | transitive | Other Target | `BSD-3-Clause OR MIT OR Apache-2.0` |
| `num-conv` | `0.2.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `num-traits` | `0.2.19` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `objc2` | `0.5.3` | transitive | Other Target | `MIT` |
| `objc2` | `0.6.5` | transitive | Other Target | `MIT` |
| `objc2-app-kit` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-app-kit` | `0.3.2` | transitive | Other Target | `Zlib OR Apache-2.0 OR MIT` |
| `objc2-cloud-kit` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-contacts` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-core-data` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-core-foundation` | `0.3.2` | transitive | Other Target | `Zlib OR Apache-2.0 OR MIT` |
| `objc2-core-graphics` | `0.3.2` | transitive | Other Target | `Zlib OR Apache-2.0 OR MIT` |
| `objc2-core-image` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-core-location` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-encode` | `4.1.0` | transitive | Other Target | `MIT` |
| `objc2-foundation` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-foundation` | `0.3.2` | transitive | Other Target | `MIT` |
| `objc2-io-surface` | `0.3.2` | transitive | Other Target | `Zlib OR Apache-2.0 OR MIT` |
| `objc2-link-presentation` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-metal` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-quartz-core` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-symbols` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-ui-kit` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-uniform-type-identifiers` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc2-user-notifications` | `0.2.2` | transitive | Other Target | `MIT` |
| `objc-sys` | `0.3.5` | transitive | Other Target | `MIT` |
| `once_cell` | `1.21.4` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `oorandom` | `11.1.5` | transitive | Windows MSVC | `MIT` |
| `orbclient` | `0.3.55` | transitive | Other Target | `MIT` |
| `ordered-float` | `5.4.0` | transitive | Windows MSVC | `MIT` |
| `owned_ttf_parser` | `0.25.1` | transitive | Windows MSVC | `Apache-2.0` |
| `page_size` | `0.6.0` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `parking_lot` | `0.12.5` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `parking_lot_core` | `0.9.12` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `percent-encoding` | `2.3.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `pico-args` | `0.5.0` | transitive | Windows MSVC | `MIT` |
| `pin-project` | `1.2.0` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `pin-project-internal` | `1.2.0` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `pin-project-lite` | `0.2.19` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `pkg-config` | `0.3.34` | transitive | Other Target | `MIT OR Apache-2.0` |
| `plain` | `0.2.3` | transitive | Other Target | `MIT/Apache-2.0` |
| `png` | `0.18.1` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `polling` | `3.12.0` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `pollster` | `0.4.0` | transitive | Windows MSVC | `Apache-2.0/MIT` |
| `polycool` | `0.4.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `portable-atomic` | `1.15.0` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `portable-atomic-util` | `0.2.8` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `potential_utf` | `0.1.6` | transitive | Windows MSVC | `Unicode-3.0` |
| `powerfmt` | `0.2.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `presser` | `0.3.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `proc-macro2` | `1.0.107` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `proc-macro-crate` | `3.5.0` | transitive | Other Target | `MIT OR Apache-2.0` |
| `profiling` | `1.0.18` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `pxfm` | `0.1.30` | transitive | Windows MSVC | `BSD-3-Clause OR Apache-2.0` |
| `quick-error` | `2.0.1` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `quick-xml` | `0.41.0` | transitive | Other Target | `MIT` |
| `quote` | `1.0.47` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `range-alloc` | `0.1.5` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `rangemap` | `1.9.0` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `raw-window-handle` | `0.6.2` | transitive | Windows MSVC | `MIT OR Apache-2.0 OR Zlib` |
| `redox_syscall` | `0.4.1` | transitive | Other Target | `MIT` |
| `redox_syscall` | `0.5.18` | transitive | Other Target | `MIT` |
| `redox_syscall` | `0.9.5` | transitive | Other Target | `MIT` |
| `r-efi` | `7.2.0` | transitive | Other Target | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` |
| `regex` | `1.13.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `regex-automata` | `0.4.19` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `regex-syntax` | `0.8.12` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `renderdoc-sys` | `1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `resvg` | `0.50.0` | direct-build | Windows MSVC | `Apache-2.0 OR MIT` |
| `rgb` | `0.8.53` | transitive | Windows MSVC | `MIT` |
| `roxmltree` | `0.21.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `rustc_version` | `0.4.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `rustc-hash` | `1.1.0` | transitive | Windows MSVC | `Apache-2.0/MIT` |
| `rustc-hash` | `2.1.4` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `rustix` | `0.38.44` | transitive | Other Target | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` |
| `rustix` | `1.1.6` | transitive | Other Target | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` |
| `rustversion` | `1.0.23` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `same-file` | `1.0.6` | transitive | Windows MSVC | `Unlicense/MIT` |
| `scoped-tls` | `1.0.1` | transitive | Other Target | `MIT/Apache-2.0` |
| `scopeguard` | `1.2.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `semver` | `1.0.28` | transitive | Other Target | `MIT OR Apache-2.0` |
| `serde` | `1.0.230` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `serde_core` | `1.0.230` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `serde_derive` | `1.0.230` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `serde_json` | `1.0.157` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `serde_spanned` | `1.1.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `sha2` | `0.11.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `sharded-slab` | `0.1.7` | transitive | Windows MSVC | `MIT` |
| `shlex` | `2.0.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `simd_cesu8` | `1.2.1` | transitive | Other Target | `Apache-2.0 OR MIT` |
| `simd-adler32` | `0.3.10` | transitive | Windows MSVC | `MIT` |
| `simdutf8` | `0.1.5` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `simplecss` | `0.2.2` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `siphasher` | `1.0.4` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `slab` | `0.4.12` | transitive | Other Target | `MIT` |
| `smallvec` | `1.16.6` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `smithay-client-toolkit` | `0.20.0` | transitive | Other Target | `MIT` |
| `smithay-clipboard` | `0.7.3` | transitive | Other Target | `MIT` |
| `smol_str` | `0.2.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `stable_deref_trait` | `1.2.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `static_assertions` | `1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `strict-num` | `0.1.1` | transitive | Windows MSVC | `MIT` |
| `stringprep` | `0.1.5` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `svgtypes` | `0.16.2` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `symlink` | `0.1.0` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `syn` | `2.0.119` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `syn` | `3.0.10` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `synstructure` | `0.14.0` | transitive | Windows MSVC | `MIT` |
| `thiserror` | `1.0.69` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `thiserror` | `2.0.21` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `thiserror-impl` | `1.0.69` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `thiserror-impl` | `2.0.21` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `thread_local` | `1.1.10` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `tiff` | `0.11.3` | transitive | Windows MSVC | `MIT` |
| `time` | `0.3.55` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `time-core` | `0.1.9` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `time-macros` | `0.2.32` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `tiny-skia` | `0.12.0` | transitive | Windows MSVC | `BSD-3-Clause` |
| `tiny-skia-path` | `0.12.0` | transitive | Windows MSVC | `BSD-3-Clause` |
| `tinystr` | `0.8.5` | transitive | Windows MSVC | `Unicode-3.0` |
| `tinytemplate` | `1.2.1` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `tinyvec` | `1.13.3` | transitive | Windows MSVC | `Zlib OR Apache-2.0 OR MIT` |
| `tokio` | `1.54.1` | transitive | Other Target | `MIT` |
| `toml` | `0.5.11` | direct-runtime | Windows MSVC | `MIT/Apache-2.0` |
| `toml` | `1.2.3+spec-1.1.0` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `toml_datetime` | `1.1.3+spec-1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `toml_edit` | `0.25.21+spec-1.1.0` | transitive | Other Target | `MIT OR Apache-2.0` |
| `toml_parser` | `1.1.7+spec-1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `toml_writer` | `1.2.0+spec-1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `tracing` | `0.1.44` | direct-runtime | Windows MSVC | `MIT` |
| `tracing-appender` | `0.2.5` | direct-runtime | Windows MSVC | `MIT` |
| `tracing-attributes` | `0.1.31` | transitive | Windows MSVC | `MIT` |
| `tracing-core` | `0.1.36` | transitive | Windows MSVC | `MIT` |
| `tracing-subscriber` | `0.3.23` | direct-runtime | Windows MSVC | `MIT` |
| `ttf-parser` | `0.25.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `type-map` | `0.5.1` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `typenum` | `1.20.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `unicode-bidi` | `0.3.18` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `unicode-ident` | `1.0.27` | transitive | Windows MSVC | `(MIT OR Apache-2.0) AND Unicode-3.0` |
| `unicode-normalization` | `0.1.26` | transitive | Windows MSVC | `(MIT OR Apache-2.0) AND Unicode-3.0` |
| `unicode-properties` | `0.1.5` | transitive | Windows MSVC | `(MIT OR Apache-2.0) AND Unicode-3.0` |
| `unicode-segmentation` | `1.14.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `unicode-width` | `0.2.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `url` | `2.5.9` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `usvg` | `0.50.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `utf_types` | `1.0.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `utf8_iter` | `1.1.0` | transitive | Windows MSVC | `Apache-2.0 OR MIT` |
| `version_check` | `0.9.5` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `walkdir` | `2.5.1` | transitive | Windows MSVC | `Unlicense/MIT` |
| `wasm-bindgen` | `0.2.130` | transitive | Other Target | `MIT OR Apache-2.0` |
| `wasm-bindgen-futures` | `0.4.80` | transitive | Other Target | `MIT OR Apache-2.0` |
| `wasm-bindgen-macro` | `0.2.130` | transitive | Other Target | `MIT OR Apache-2.0` |
| `wasm-bindgen-macro-support` | `0.2.130` | transitive | Other Target | `MIT OR Apache-2.0` |
| `wasm-bindgen-shared` | `0.2.130` | transitive | Other Target | `MIT OR Apache-2.0` |
| `wayland-backend` | `0.3.17` | transitive | Other Target | `MIT` |
| `wayland-client` | `0.31.15` | transitive | Other Target | `MIT` |
| `wayland-csd-frame` | `0.3.0` | transitive | Other Target | `MIT` |
| `wayland-cursor` | `0.31.14` | transitive | Other Target | `MIT` |
| `wayland-protocols` | `0.32.13` | transitive | Other Target | `MIT` |
| `wayland-protocols-experimental` | `20250721.0.1` | transitive | Other Target | `MIT` |
| `wayland-protocols-misc` | `0.3.12` | transitive | Other Target | `MIT` |
| `wayland-protocols-wlr` | `0.3.12` | transitive | Other Target | `MIT` |
| `wayland-scanner` | `0.31.11` | transitive | Other Target | `MIT` |
| `wayland-sys` | `0.31.11` | transitive | Other Target | `MIT` |
| `webbrowser` | `1.2.8` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `web-sys` | `0.3.107` | transitive | Other Target | `MIT OR Apache-2.0` |
| `web-time` | `1.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `weezl` | `0.1.12` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `weezl` | `0.2.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `wgpu` | `27.0.1` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `wgpu-core` | `27.0.3` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `wgpu-core-deps-windows-linux-android` | `27.0.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `wgpu-hal` | `27.0.4` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `wgpu-types` | `27.0.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `winapi` | `0.3.9` | transitive | Windows MSVC | `MIT/Apache-2.0` |
| `winapi-i686-pc-windows-gnu` | `0.4.0` | transitive | Other Target | `MIT/Apache-2.0` |
| `winapi-util` | `0.1.11` | transitive | Windows MSVC | `Unlicense OR MIT` |
| `winapi-x86_64-pc-windows-gnu` | `0.4.0` | transitive | Other Target | `MIT/Apache-2.0` |
| `windows` | `0.101.0` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `windows` | `0.58.0` | direct-runtime | Windows MSVC | `MIT OR Apache-2.0` |
| `windows_aarch64_gnullvm` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_aarch64_msvc` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_i686_gnu` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_i686_gnullvm` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_i686_msvc` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_x86_64_gnu` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_x86_64_gnullvm` | `0.52.6` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows_x86_64_msvc` | `0.52.6` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-collections` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-core` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-core` | `0.58.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-core` | `0.62.2` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-future` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-implement` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-implement` | `0.58.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-implement` | `0.60.2` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-interface` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-interface` | `0.58.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-interface` | `0.59.3` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-link` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-link` | `0.2.1` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-numerics` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-reference` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-result` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-result` | `0.2.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-result` | `0.4.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-strings` | `0.1.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-strings` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-strings` | `0.5.1` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-sys` | `0.101.0` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-sys` | `0.52.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-sys` | `0.59.0` | transitive | Other Target | `MIT OR Apache-2.0` |
| `windows-sys` | `0.61.2` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-targets` | `0.52.6` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-threading` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `windows-time` | `0.101.0` | transitive | Windows MSVC | `MIT OR Apache-2.0` |
| `winit` | `0.30.13` | transitive | Windows MSVC | `Apache-2.0` |
| `winnow` | `1.0.5` | transitive | Windows MSVC | `MIT` |
| `winres` | `0.1.12` | direct-build | Windows MSVC | `MIT` |
| `writeable` | `0.6.4` | transitive | Windows MSVC | `Unicode-3.0` |
| `x11rb` | `0.13.2` | transitive | Other Target | `MIT OR Apache-2.0` |
| `x11rb-protocol` | `0.13.2` | transitive | Other Target | `MIT OR Apache-2.0` |
| `xcursor` | `0.3.12` | transitive | Other Target | `MIT` |
| `xkbcommon-dl` | `0.4.2` | transitive | Other Target | `MIT` |
| `xkeysym` | `0.2.1` | transitive | Other Target | `MIT OR Apache-2.0 OR Zlib` |
| `yoke` | `0.8.4` | transitive | Windows MSVC | `Unicode-3.0` |
| `yoke-derive` | `0.8.4` | transitive | Windows MSVC | `Unicode-3.0` |
| `zerocopy` | `0.8.66` | transitive | Windows MSVC | `BSD-2-Clause OR Apache-2.0 OR MIT` |
| `zerocopy-derive` | `0.8.66` | transitive | Windows MSVC | `BSD-2-Clause OR Apache-2.0 OR MIT` |
| `zerofrom` | `0.1.8` | transitive | Windows MSVC | `Unicode-3.0` |
| `zerofrom-derive` | `0.1.8` | transitive | Windows MSVC | `Unicode-3.0` |
| `zerotrie` | `0.2.5` | transitive | Windows MSVC | `Unicode-3.0` |
| `zerovec` | `0.11.9` | transitive | Windows MSVC | `Unicode-3.0` |
| `zerovec-derive` | `0.11.7` | transitive | Windows MSVC | `Unicode-3.0` |
| `zlib-rs` | `0.6.9` | transitive | Windows MSVC | `Zlib` |
| `zmij` | `1.0.23` | transitive | Windows MSVC | `MIT` |
| `zune-core` | `0.5.4` | transitive | Windows MSVC | `MIT OR Apache-2.0 OR Zlib` |
| `zune-jpeg` | `0.5.15` | transitive | Windows MSVC | `MIT OR Apache-2.0 OR Zlib` |

---

## 4. 复核命令

```powershell
cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json |
  Select-Object -ExpandProperty packages |
  Where-Object { $_.name -ne "meeting-capture" } |
  Sort-Object name, version |
  Select-Object name, version, license
```
