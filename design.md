# 项目规格说明书：PowerDeck（Windows 无线设备常驻任务栏电量监控工具 · Rust 版）

## 1. 项目概述与核心目标

* **项目名称**：PowerDeck
* **目标平台**：Windows 10 (19041+) / Windows 11（主力架构 `x86_64-pc-windows-msvc`，源码兼容 `aarch64-pc-windows-msvc`）
* **运行形态**：单文件便携版（`PowerDeck.exe`），免安装、零外部运行时依赖、零后台遥测、常驻系统托盘（支持单图标聚合与多图标独立两种模式），不依赖任何厂商驱动软件（如 G HUB、Synapse、Armoury Crate）。
* **性能与资源指标（Rust 原生目标）**：
  * **单文件体积**：Release 裁剪后目标 **2–5 MB**。
  * **常驻内存占用**：后台静默驻留 **< 10 MB**（私有工作集），Flyout 面板或向导窗口展开期间 **< 15 MB**（远优于原 30 MB 上限）。
  * **启动耗时**：冷启动至托盘图标就绪 **< 150 ms**，后台空闲 CPU 占用趋近于 `0%`。
* **核心功能**：自动发现并聚合蓝牙外设（键鼠、耳机、手柄）与 2.4G 私有协议无线设备（以罗技 HID++ 为代表）的实时电量与充电状态，在任务栏托盘直观展示高 DPI 清晰数字/电池图标，支持休眠保持、空闲防唤醒、低电量系统通知，以及面向未知 2.4G 外设的 30 秒通用 HID 协议嗅探适配。

---

## 2. 技术栈、依赖选型与工程约束

### 2.1 核心技术栈

* **开发语言**：Rust（Edition 2021 / 2024，MSVC 工具链）。
* **UI 与图形方案**：**纯 Win32 + Direct2D / DirectWrite / WIC**，不引入重型第三方 UI 框架（无 Electron / WebView2 / WinUI 3 / WPF / egui / Slint），最大化原生体验与极低内存占用。
* **并发模型**：**轻量级原生线程模型**（`std::thread` + Channel + Win32 消息循环），不引入 Tokio 等重型异步运行时，完美契合 Win32 句柄、HID Overlapped I/O 与 WinRT 回调。

### 2.2 核心 Crate 依赖选型

| Crate | 用途说明 | 约束与选型理由 |
| :--- | :--- | :--- |
| `windows` | 微软官方 Win32 + WinRT Rust 绑定 | 按需精确启用 Feature（见下表），编译期类型安全，零额外运行时封装层 |
| `serde` + `serde_json` | 配置文件 `config.json` 序列化与反序列化 | 仅开启 `derive` 与最小特性，配置 Schema 清晰易演进 |
| `crossbeam-channel` | 多采集线程与调度器间的事件/指令通道 | 支持 `select!` 与 `recv_timeout`，比标准库更适合多源调度与唤醒控制（亦可替换为 `std::sync::mpsc`） |
| `thiserror` | 底层 Win32 / HID / 协议解析错误定义 | 零运行时开销的结构化错误枚举 |
| `tracing`（可选） | 结构化诊断日志 | 默认静默零写盘，仅在传入 `--debug` 启动参数时输出滚动日志文件 |
| `winresource` *(build-dep)* | 构建期资源嵌入 | 在 `build.rs` 中编译并嵌入应用图标、版本元信息及 Per-Monitor V2 DPI 感知 Manifest |

> **`windows` Crate 精确 Feature 集**：`Win32_Foundation`、`Win32_System_Threading`、`Win32_System_Registry`、`Win32_System_Power`、`Win32_System_RemoteDesktop`、`Win32_System_IO`、`Win32_System_LibraryLoader`、`Win32_System_Com`、`Win32_UI_WindowsAndMessaging`、`Win32_UI_Shell`、`Win32_UI_HiDpi`、`Win32_UI_Input_KeyboardAndMouse`、`Win32_UI_Input_XboxController`、`Win32_Graphics_Gdi`、`Win32_Graphics_Dwm`、`Win32_Graphics_Direct2D`、`Win32_Graphics_Direct2D_Common`、`Win32_Graphics_DirectWrite`、`Win32_Graphics_Imaging`、`Win32_Devices_DeviceAndDriverInstallation`、`Win32_Devices_HumanInterfaceDevice`、`Win32_Devices_Properties`、`Win32_Storage_FileSystem`、`Devices_Bluetooth`、`Devices_Bluetooth_GenericAttributeProfile`、`Storage_Streams`。

### 2.3 Release 编译与单文件裁剪配置

主入口顶部声明 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` 隐藏控制台窗口，并在 `Cargo.toml` 配置极致体积优化：

```toml
[profile.release]
opt-level = "s"        # 平衡体积与渲染性能（或 "z" 进一步压缩）
lto = "fat"            # 全程序链接期优化，消除未使用的 Win32/WinRT 符号
codegen-units = 1      # 单代码生成单元最大化内联与裁剪
panic = "abort"        # 移除展开表减小体积（注意：线程边界隔离需改为 Result 或在 dev 下测试）
strip = "symbols"      # 剥离调试符号
```

> **说明**：若需在生产版本中对第三方驱动或 FFI 回调边界使用 `std::panic::catch_unwind` 做异常兜底，可将 `panic` 保留为 `"unwind"`（体积仅增加约 100–200 KB），并在所有 `extern "system"` 窗口过程与线程入口处严格拦截 panic，严禁 panic 跨越 FFI 边界导致 UB。

同时通过 `assets/PowerDeck.manifest` 声明 `<dpiAwareness>PerMonitorV2</dpiAwareness>` 与 Windows 10/11 兼容性 GUID，保证多屏不同缩放比下托盘图标与 Flyout 卡片始终清晰无模糊。

### 2.4 工程安全与资源管理规范

* **单实例互斥锁**：启动时调用 `CreateMutexW` 创建全局命名互斥体 `Global\PowerDeck_SingleInstance_Mutex`；若 `GetLastError() == ERROR_ALREADY_EXISTS`，则通过 `FindWindowW` 定位既有隐藏宿主窗口并发送 `WM_APP_SHOW_FLYOUT` 唤醒面板，当前进程立即退出。
* **RAII 安全句柄封装（杜绝泄漏）**：所有 Win32/GDI/内核句柄**严禁裸指针或原始句柄跨模块流转**，必须通过 `Drop` 包装类型在 `src/win32/raii.rs` 中统一管理：

| RAII 包装类型 | 底层 Win32 类型 | `Drop` 自动释放 API |
| :--- | :--- | :--- |
| `OwnedIcon` | `HICON` | `DestroyIcon` |
| `OwnedHandle` | `HANDLE` | `CloseHandle` |
| `OwnedDevInfo` | `HDEVINFO` | `SetupDiDestroyDeviceInfoList` |
| `OwnedMenu` | `HMENU` | `DestroyMenu` |
| `OwnedMutex` | `HANDLE` | `ReleaseMutex` + `CloseHandle` |
| `OwnedDeviceNotify` | `HDEVNOTIFY` | `UnregisterDeviceNotification` |
| `OwnedBitmap` / `OwnedDc` | `HBITMAP` / `HDC` | `DeleteObject` / `DeleteDC` |

* **`unsafe` 边界与错误隔离**：所有 `unsafe` FFI 与 COM/WinRT 交互严格收敛在 `src/win32/` 模块内并暴露安全 Rust 接口；各采集器运行在独立工作线程内，所有硬件读取均返回 `Result`，单个设备或异常驱动的错误仅记录并降级该设备状态，绝不得导致主进程崩溃。

---

## 3. 系统总体架构与原生线程并发模型

PowerDeck 采用**单向数据流 + 状态快照推送**架构，将“硬件 I/O”、“业务状态机”与“UI 消息渲染”彻底解耦：

```mermaid
flowchart LR
    subgraph Providers["采集层 (独立 std::thread 与 WinRT 回调)"]
        P1["BluetoothPnpProvider\nCfgMgr32 + WinRT BLE GATT"]
        P2["LogitechHidProvider\nSetupAPI + HID++ Overlapped I/O"]
        P3["GamepadProvider\nXInput + DualSense/DualShock HID"]
        P4["CustomHidProbe\n按需启停 30s 嗅探线程"]
    end

    subgraph Core["调度与状态层 (Manager Thread)"]
        BM["BatteryManager\n多源合并 / 休眠保持 / 空闲防唤醒 / 低电滞回"]
        CM["ConfigManager\nconfig.json 原子读写 / 自启注册表"]
    end

    subgraph UI["UI 主线程 (Win32 Message Loop)"]
        HOST["MessageHost 隐藏宿主窗口\n系统电源/锁屏/热插拔/主题/DPI/TaskbarCreated"]
        TRAY["TrayManager + IconRenderer\nDirect2D/DirectWrite/WIC -> OwnedIcon"]
        FLY["FlyoutWindow\nDWM 圆角亚克力 + Direct2D 设备卡片"]
        WIZ["ProbeWizardWindow\n30 秒协议嗅探向导窗口"]
    end

    P1 -->|"ProviderEvent"| BM
    P2 -->|"ProviderEvent"| BM
    P3 -->|"ProviderEvent"| BM
    P4 -->|"ProbeEvent"| BM
    HOST -->|"SystemEvent / UiCommand"| BM
    BM <--> CM
    BM -->|"Arc Snapshot + PostMessageW"| HOST
    HOST --> TRAY
    HOST --> FLY
    HOST --> WIZ
```

### 3.1 线程分工与协作机制

1. **UI 主线程（STA，运行 Win32 `GetMessageW` 消息循环）**：
   * 负责 `MessageHost`、`TrayManager`、`FlyoutWindow`、`ContextMenu` 与 `ProbeWizardWindow`。
   * **绝对不执行任何阻塞式设备枚举、文件读取或网络/蓝牙 I/O**，保证托盘点击、右键菜单与动画响应零卡顿。
   * 后台状态更新后，调度器将最新不可变快照写入共享槽位（`Arc<Mutex<Arc<AppSnapshot>>>`），再调用 `PostMessageW(host_hwnd, WM_APP_STATE_UPDATED, 0, 0)` 通知主线程读取最新快照并按需重绘托盘图标与已展开的卡片。
2. **Manager 调度线程（单个后台线程）**：
   * 负责聚合所有 `ProviderEvent`、接收来自 UI 的 `UiCommand` 与 `SystemEvent`（锁屏、睡眠、热插拔、手动刷新），驱动定时轮询节奏（默认 60 秒）与状态机流转，并调用 `ConfigManager` 持久化配置变更。
3. **Providers 采集与事件监听线程**：
   * 轮询型任务（Bluetooth PnP、XInput、普通 HID 读取）在独立采集线程中按调度指令执行，避免阻塞 Manager。
   * 长连接事件型任务（罗技 HID++ 异步读取、PS 手柄报文监听、WinRT BLE GATT 订阅、30 秒嗅探向导）各自运行在轻量线程或 COM MTA 线程中，实时通过 Channel 上报。
4. **优雅退出协议**：
   * 收到退出命令后，置位全局 `Arc<AtomicBool>` 停止标志，触发所有 Overlapped I/O 的 `stop_event`（`SetEvent`）及 `CancelIoEx`，关闭 Channel 发送端；等待工作线程短时 Join（超时上限 1 秒）后销毁托盘图标并调用 `PostQuitMessage(0)`，确保退出毫秒级响应且不残留幽灵托盘图标。

---

## 4. 核心模块详细设计

### 4.1 设备电量采集层（`BatteryProvider` Trait 与多通道实现）

所有设备采集器实现统一 Rust Trait，向 `BatteryManager` 上报标准化的 `ProviderEvent`：

```rust
pub trait BatteryProvider: Send + 'static {
    /// 采集器唯一名称（用于日志与错误隔离）
    fn name(&self) -> &'static str;

    /// 启动长期事件监听（如 HID 异步广播、BLE GATT 订阅）；无需监听的通道可为空实现
    fn start(&mut self, tx: Sender<ProviderEvent>, shutdown: Arc<AtomicBool>) -> Result<(), ProviderError>;

    /// 执行一次主动快照采集（受空闲防唤醒策略节流）
    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError>;

    /// 设备热插拔时触发的增量重枚举钩子
    fn on_device_change(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        self.poll(tx)
    }

    /// 停止监听并释放句柄
    fn shutdown(&mut self);
}
```

#### 1. 标准蓝牙设备采集器（`BluetoothPnpProvider`）

* **实现原理**：不主动高频建立 BLE 连接（避免设备耗电或抢占蓝牙耳机音频通道），优先直接读取 Windows 系统缓存的 PnP 设备节点属性。
* **主通道（Win32 CfgMgr32）**：
  * 调用 `CM_Get_Device_ID_List_SizeW` + `CM_Get_Device_ID_ListW`（枚举蓝牙/BTHLE 设备枚举器）及 `CM_Locate_DevNodeW` 获取 `DEVINST`。
  * 调用 `CM_Get_DevNode_PropertyW` 读取以下属性：
    * 连接状态：`DEVPKEY_Device_IsConnected`（`{83DA6326-97A6-4088-9453-A1923F573B29}, 15`，`DEVPROP_TYPE_BOOLEAN`）
    * 电池电量：`DEVPKEY_Device_BatteryLevel`（`{104EA319-6EE2-4701-BD47-8DDBF425BBE5}, 2`，`DEVPROP_TYPE_BYTE`，值域 `0..=100`）
    * 设备名称：`DEVPKEY_NAME`（优先结合蓝牙父节点友好名，避免仅显示“Bluetooth Low Energy GATT compliant HID device”）
* **补充通道（WinRT BLE GATT）**：
  * 针对未在 PnP 属性中上报电量但暴露标准 BLE GATT Battery Service（`UUID: 0x180F`，Characteristic `0x2A19`）的设备，在独立 COM MTA 线程（`CoInitializeEx(COINIT_MULTITHREADED)`）中通过 `windows::Devices::Bluetooth::GenericAttributeProfile` 枚举并订阅 `ValueChanged` 事件。
  * 通过 WinRT 原生 `AsyncOperationCompletedHandler` 与 `TypedEventHandler` 回调直接向 `Sender<ProviderEvent>` 投递电量字节，全程无需引入 Tokio。

#### 2. 罗技 2.4G / Bolt / Unifying / LIGHTSPEED 采集器（`LogitechHidProvider`）

* **设备枚举与共享打开**：
  * 使用 `SetupDiGetClassDevsW(&GUID_DEVINTERFACE_HID)` 枚举系统 HID 设备接口，调用 `HidD_GetAttributes` 与 `HidD_GetPreparsedData` + `HidP_GetCaps` 筛选满足 `VendorID == 0x046D` 且 `UsagePage ∈ {0xFF00, 0xFF43}` 的 Vendor Defined 通信端点。
  * 打开句柄时必须指定 `FILE_SHARE_READ | FILE_SHARE_WRITE` 与 `FILE_FLAG_OVERLAPPED`，确保与系统或其他罗技工具安全共存且不阻塞。
* **协议握手与设备索引遍历**：
  * 区分短报文（Report ID `0x10`，长度 7 字节）与长报文（Report ID `0x11`，长度 20 字节）。
  * 对接收器端点依次探测子设备索引 `0x01..=0x06`，对有线/独立 Dongle 探测直连索引 `0xFF`。
  * 先发送 Root Feature (`0x0000`) Ping (`Function 0x01`) 验证设备支持 HID++ 2.0 及获取协议版本号，并查询设备名称特性（`0x0005` Device Name）填充可读名称。
* **HID++ 2.0 电池特性按优先级查询**：
  1. `0x1004`（**Unified Battery**）：读取精确电量百分比、电量等级与充电状态（未充电 / 充电中 / 慢充 / 已充满 / 错误）。
  2. `0x1000`（**Battery Status**）：读取电量百分比、下一级阈值与充电状态。
  3. `0x1001`（**Battery Voltage**）或 `0x1F20`（**ADC Measurement**）：读取电池毫伏（mV）电压值，通过内置单节锂电池标准放电曲线分段线性插值表映射为百分比：
     * `>= 4200 mV -> 100%`
     * `4060 mV -> 85%`
     * `3850 mV -> 50%`
     * `3680 mV -> 20%`
     * `<= 3400 mV -> 0%`
* **Overlapped I/O 事件驱动监听**：
  * 为每个已打开的接收器/设备句柄分配 `ReadFile` Overlapped 结构与 `io_event`，监听线程阻塞在 `WaitForMultipleObjects(&[io_event, stop_event], false, INFINITE)`。
  * 即时捕获设备插拔充电线、状态变化广播及休眠唤醒事件，零轮询延迟刷新 UI；收到 `stop_event` 后立即调用 `CancelIoEx` 安全退出。

#### 3. 游戏手柄采集器（`GamepadProvider`）

* **Xbox 手柄（XInput）**：
  * 运行时通过 `LoadLibraryW` 动态加载 `xinput1_4.dll`（缺失时自动降级 `xinput9_1_0.dll`），遍历手柄槽位 `0..=3` 调用 `XInputGetBatteryInformation`。
  * 过滤 `BATTERY_TYPE_DISCONNECTED`，将 `BATTERY_TYPE_WIRED` 标记为有线供电/充电状态，将 `BATTERY_LEVEL_EMPTY / LOW / MEDIUM / FULL` 分别映射为 `5% / 25% / 60% / 100%`。
* **PlayStation 手柄（HID 报文解析）**：
  * 识别 `VID == 0x054C` 下的 **PS5 DualSense (`PID 0x0CE6` / Edge `0x0DF2`)** 与 **PS4 DualShock 4 (`PID 0x05C4 / 0x09CC`)**。
  * 严格区分 **USB 与 Bluetooth 两种传输模式的 Report ID 及偏移位置**：
    * DualSense USB：Report ID `0x01`，电量状态字节位于偏移 `53`（部分固件为 `54`，按报文头长度校验）。
    * DualSense Bluetooth：Report ID `0x31`，电量状态字节位于偏移 `54`。
    * DualShock 4 USB：Report ID `0x01`，状态字节位于偏移 `30`（低 4 位为 `0..=10` 档位，位 4 为有线充电标志）。
    * DualShock 4 Bluetooth：Report ID `0x11`，状态字节位于偏移 `32`。
  * 解析电量字节低 4 位（`0..=10` 档位线性映射为 `0%~100%`）及高 4 位充电状态（放电 / 充电中 / 已充满）。

#### 4. 未知 2.4G 设备通用嗅探引擎（`CustomHidProbe` & `CustomHidRuleProvider`）

* **30 秒协议嗅探向导引擎（`CustomHidProbe`）**：
  * 仅在用户主动开启向导时启动独立嗅探线程，枚举当前所有 `UsagePage >= 0xFF00` 且非已知内置协议接管的 HID 设备。
  * 采集初始 Input/Feature Report 基线快照后，引导用户拨动设备电源开关、切换模式或插拔充电线。
  * **特征过滤算法**：
    * 剔除全程未发生变化的恒定字节。
    * 剔除高频抖动字节（例如连续变化次数过多、疑似鼠标位移或时间戳计数器的偏移）。
    * 筛选候选 `(VID, PID, UsagePage, ReportId, ByteOffset, Bitmask)`，检查采样值是否落在 `0..=100` 或 `0..=10` 有效区间，按置信度排序供用户在向导中核对当前大致电量。
* **规则持久化与自动解析（`CustomHidRuleProvider`）**：
  * 用户确认并命名后，将规则持久化至 `config.json` 的 `custom_hid_rules` 列表（含 `vid`, `pid`, `usage_page`, `report_id`, `byte_offset`, `bitmask`, `scale_max`, `charging_byte_offset` 可选）。
  * 后续程序启动时由 `CustomHidRuleProvider` 自动加载并按规则定时/事件解析该设备电量。

---

### 4.2 生命周期、状态机与省电控制（`BatteryManager`）

#### 核心数据模型

```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String); // 稳定唯一标识，如 "bt:<instance>" / "logi:<pid>:<slot>" / "pad:xinput:0"

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceProtocol {
    Ble,
    Hid24G,
    Gamepad,
    CustomHid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargingState {
    Discharging,
    Charging,
    Full,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub alias: Option<String>,
    pub level: Option<u8>,              // 0..=100，保留最后已知电量
    pub charging: ChargingState,
    pub is_connected: bool,
    pub is_sleeping: bool,
    pub protocol: DeviceProtocol,
    pub last_updated: SystemTime,
}
```

#### 核心策略与状态机

1. **休眠状态保持**：
   * 无线键鼠进入省电休眠时通常不再响应 HID 查询，或接收器返回资源不可用错误（如 HID++ `0x08 ResourceError` / `0x09 UnknownDevice`）。
   * 采集器超时或收到休眠错误时，**严禁将电量重置为 `0%` 或移除设备**，必须保留 `level`（即 `LastKnownLevel`）并置 `is_sleeping = true`，同时保留原有 `last_updated` 时间戳以在 UI 中显示“休眠中 · N 分钟前”。
2. **空闲防唤醒（Idle Guard）**：
   * 隐藏主窗口调用 `WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION)` 监听 `WM_WTSSESSION_CHANGE`（`WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`）。
   * 监听 `WM_POWERBROADCAST`（`PBT_APMSUSPEND` 系统休眠暂停轮询，`PBT_APMRESUMEAUTOMATIC` 唤醒后延迟 2 秒触发一次全量刷新）。
   * 每次定时轮询触发前调用 `GetLastInputInfo` 计算用户无键鼠操作时长；若超过 **10 分钟**（可配置）或处于锁屏状态，则跳过主动轮询，仅保留被动事件接收，避免阻止无线外设进入深度休眠或阻止显示器熄屏。
3. **热插拔即时感知**：
   * 隐藏主窗口通过 `RegisterDeviceNotificationW` 订阅 `DBT_DEVTYP_DEVICEINTERFACE`（`GUID_DEVINTERFACE_HID` 与蓝牙设备接口），响应 `WM_DEVICECHANGE`（`DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE`）。
   * 在 Manager 线程内引入 **500 ms 防抖窗口**，合并连续到达的多个 USB/复合设备枚举事件后触发一次增量重枚举，实现插入接收器或蓝牙重连后的秒级识别。
4. **低电量滞回防抖状态机**：
   * 每个 `DeviceId` 在内存中维护独立状态 `has_notified_low_battery: bool`。
   * **触发条件**：`low_battery_threshold > 0` 且 `level <= low_battery_threshold`（默认 `20%`）且 `charging == Discharging` 且 `!has_notified_low_battery`。触发一次标题为 `PowerDeck` 的系统通知，并将标志置为 `true`。
   * **重置条件**：仅当 `level >= low_battery_threshold.saturating_add(5)` 时，才将标志重置为 `false`，彻底防止电量在临界点波动导致反复弹窗。
   * **通知发送机制**：优先通过 `Shell_NotifyIconW`（`NIF_INFO` + `NIIF_USER`）发送气泡/Toast 通知（Windows 10/11 原生以现代 Toast 样式渲染，且单文件绿色便携版无需在开始菜单安装快捷方式即可生效）；并在通知封装层预留 HKCU 临时 AUMID 注册接口以便后续扩展交互式 WinRT Toast。

---

### 4.3 任务栏托盘与高 DPI 图标渲染层（`TrayManager` & `IconRenderer`）

* **Direct2D + DirectWrite + WIC 离屏矢量渲染管线**：
  * 根据当前任务栏所在显示器的真实 DPI（通过 `GetDpiForWindow` / `GetDpiForMonitor` 适配 `96 / 120 / 144 / 192`），计算目标图标像素尺寸 `16x16` 至 `32x32`（对应 `GetSystemMetricsForDpi(SM_CXSMICON, dpi)`）。
  * 创建 WIC 32bpp 预乘 ARGB 位图（`GUID_WICPixelFormat32bppPBGRA`）与 Direct2D WIC Bitmap RenderTarget，使用 DirectWrite 精确排版高对比度无衬线字体（优先 `Segoe UI Variable` / `Segoe UI` 半粗体）与矢量几何路径。
  * 将渲染完成的像素缓冲区写入 `CreateDIBSection` 并结合单色掩码位图调用 `CreateIconIndirect` 生成 `OwnedIcon`。
  * **零句柄泄漏保证**：通过 `Shell_NotifyIconW(NIM_MODIFY)` 更新图标后，将新 `OwnedIcon` 存入托盘槽位结构体，旧 `OwnedIcon` 离开作用域自动触发 `Drop -> DestroyIcon`。
* **系统主题自适应**：
  * 读取注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize` 下的 `SystemUsesLightTheme`（控制任务栏托盘图标颜色）与 `AppsUseLightTheme`（控制 Flyout 卡片主题）。
  * 监听 `WM_SETTINGCHANGE`（当 `lParam == "ImmersiveColorSet"`）与 `WM_DPICHANGED`，毫秒级重绘所有托盘图标。
  * 深色任务栏采用纯白文字/轮廓（`#FFFFFF`），浅色任务栏采用纯黑文字/轮廓（`#111111`），确保高对比度清晰可辨。
* **视觉状态编码**：
  * **正常状态**：显示清晰的两位或三位数字百分比（如 `85`、`100`），或可选电池轮廓+填充条样式。
  * **充电状态**：数字/电池旁叠加高对比度绿色（`#34C759`）或高亮闪电矢量角标。
  * **低电量状态**（低于阈值且未充电）：数字或填充条切换为警示红（`#FF3B30`）。
  * **休眠/离线状态**：整体降低透明度（约 `50%`）或灰显（`#8E8E93`），保留最后已知电量数字。
* **多模式切换与 Explorer 重启自愈**：
  * **单图标聚合模式（默认）**：托盘仅占 1 个图标位置；默认展示当前在线设备中电量最低的设备，支持在右键菜单或 Flyout 卡片中固定指定主设备（`pinned_device_id`）；悬停 Tooltip 动态汇总所有设备简要电量。
  * **多图标独立模式**：为每个未隐藏的无线设备分配独立 `uID` 与 `NOTIFYICONDATAW` 实例，点击任意图标均展开 Flyout 并高亮对应设备。
  * **任务栏重建自愈**：启动时调用 `RegisterWindowMessageW("TaskbarCreated")`；当 `explorer.exe` 崩溃重启广播该消息时，自动重新向 Shell 注册全部当前活跃的托盘图标。

---

### 4.4 原生 UI 交互层（纯 Win32 + Direct2D/DirectWrite）

#### 1. 隐藏消息宿主窗口（`MessageHost`）
* 零可见像素的隐藏顶层窗口（非 `HWND_MESSAGE`，因为 `HWND_MESSAGE` 无法接收 `TaskbarCreated` 与 `WM_SETTINGCHANGE` 广播），统一路由托盘回调（`WM_APP_TRAY_CALLBACK`）、状态更新（`WM_APP_STATE_UPDATED`）、系统电源/锁屏、设备热插拔与主题变化消息。

#### 2. Flyout 设备状态卡片（`FlyoutWindow`）
* **窗口属性与定位**：
  * 无边框置顶工具窗：`WS_POPUP`，扩展样式 `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`。
  * 通过 `Shell_NotifyIconGetRect` 获取被点击托盘图标的精确屏幕矩形，结合 `MonitorFromPoint` + `GetMonitorInfoW(rcWork)` 计算防溢出弹出坐标，自动适配任务栏停靠在底部/顶部/左侧/右侧及多显示器不同缩放比。
  * 监听 `WM_ACTIVATE`：收到 `WA_INACTIVE`（失焦）或按下 `Esc` 键时立即隐藏窗口。
* **Windows 11 现代视觉与降级**：
  * 调用 `DwmSetWindowAttribute` 启用系统圆角（`DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`）、暗黑标题/边框属性（`DWMWA_USE_IMMERSIVE_DARK_MODE`）及亚克力/云母材质背景（`DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW`）。
  * 在 Windows 10 或不支持系统 Backdrop 的环境下自动降级为柔和圆角半透明深/浅色卡片，保持统一现代美感。
* **卡片内容与交互（Direct2D + DirectWrite 自绘）**：
  * 列出所有未隐藏设备，每张设备行条目包含：
    * **设备名称**（优先显示自定义别名，右键条目可弹出轻量原生输入窗进行重命名，或一键设为主显示设备）。
    * **连接协议胶囊标签**（`BLE` / `2.4G` / `Gamepad` / `HID`）。
    * **精确百分比进度条**与**充电状态文字**（如“85% · 充电中”）。
    * **状态时间戳**（如“刚刚更新”、“3 分钟前”或“休眠中 · 15 分钟前”）。
  * 顶部精简标题栏显示 `PowerDeck` 标识与一键刷新图标按钮；窗口高度随设备数量自适应（超出最大高度时支持鼠标滚轮滚动）。
* **极低内存生命周期控制**：
  * `FlyoutWindow` 隐藏超过 5 秒后主动释放 `ID2D1HwndRenderTarget` 与 Direct2D 缓存资源，确保后台长期驻留时进程内存回归 **< 10 MB**。

#### 3. 托盘右键上下文菜单（`ContextMenu`）
* 基于 Win32 `CreatePopupMenu` + `TrackPopupMenuEx`（使用 `OwnedMenu` RAII 管理），并根据当前系统深浅色动态启用沉浸式深色菜单样式，完整提供以下菜单项：
  1. **立即刷新电量**
  2. **显示模式切换**（单选：聚合单图标 / 设备独立图标）
  3. **设备管理子菜单**（列出全部已发现设备，勾选控制显示/隐藏，并支持在单图标模式下固定主设备）
  4. **添加未知 2.4G 设备...**（打开 30 秒协议嗅探向导窗口）
  5. **低电量提醒阈值**（单选子菜单：`10%` / `15%` / `20%` / `30%` / `关闭`）
  6. **开机自动启动**（勾选切换注册表自启项）
  7. **退出 PowerDeck**

#### 4. 未知 2.4G 设备 30 秒嗅探向导（`ProbeWizardWindow`）
* 独立原生 Win32 窗口（遵循系统 DPI 与深浅色主题，组合 Direct2D 倒计时进度条与原生列表/按钮控件），采用 3 步式交互：
  1. **步骤 1 · 环境准备与设备快照**：扫描当前 `UsagePage >= 0xFF00` 的候选 HID 设备，提示用户确保待配对设备已开启。
  2. **步骤 2 · 30 秒协议嗅探**：启动后台嗅探线程与 30 秒倒计时，引导用户拨动电源开关或插拔充电线；界面实时展示检测到的候选设备与变化字节偏移、当前原始数值及推测百分比。
  3. **步骤 3 · 电量确认与保存**：用户勾选与设备真实电量吻合的候选项、自定义设备名称后点击保存，规则立即写入 `config.json` 并激活实时监控。
* 窗口关闭或点击取消时，立即终止嗅探线程、释放所有枚举打开的 HID 句柄并销毁渲染资源。

---

### 4.5 配置持久化、开机自启与诊断规范（`ConfigManager`）

* **配置文件路径**：`%APPDATA%\PowerDeck\config.json`（通过 `SHGetKnownFolderPath(FOLDERID_RoamingAppData)` 获取标准路径）。
* **配置 Schema 示例**：

```json
{
  "schema_version": 1,
  "display_mode": "SingleAggregate",
  "pinned_device_id": null,
  "poll_interval_secs": 60,
  "idle_pause_secs": 600,
  "low_battery_threshold": 20,
  "icon_style": "Number",
  "aliases": {
    "logi:4093:1": "GPW 鼠标"
  },
  "hidden_devices": [],
  "custom_hid_rules": [
    {
      "name": "无线机械键盘",
      "vid": 1234,
      "pid": 5678,
      "usage_page": 65280,
      "report_id": 1,
      "byte_offset": 4,
      "bitmask": 127,
      "scale_max": 100,
      "charging_byte_offset": 4,
      "charging_bitmask": 128
    }
  ]
}
```

* **原子写入机制**：每次保存先序列化至同目录 `config.json.tmp` 并调用 `File::sync_all()`，随后调用 `MoveFileExW(tmp, target, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` 原子替换，防止系统异常掉电导致配置文件损坏或清空；若读取损坏文件则自动备份为 `config.json.bak` 并回退默认配置。
* **开机自动启动**：通过 Win32 Registry API 读写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下键名 `PowerDeck`；写入值使用双引号包裹当前可执行文件完整路径（如 `"D:\Tools\PowerDeck.exe"`），避免路径含空格时启动失败。
* **零打扰诊断日志**：默认不创建任何日志文件；传入 `--debug` 启动参数时开启轻量滚动日志，输出至 `%APPDATA%\PowerDeck\powerdeck.log`（上限 2 MB，自动轮转 1 份历史），方便排查特定设备的 HID++ / BLE 协议报文。

---

## 5. Rust 工程目录结构规范

```text
PowerDeck/
├── Cargo.toml                          # 项目配置、精确 windows crate 特性与 release 裁剪参数
├── build.rs                            # 嵌入应用图标、版本信息与 Per-Monitor V2 DPI Manifest
├── assets/
│   ├── PowerDeck.ico                   # 应用默认多分辨率图标
│   └── PowerDeck.manifest              # Per-Monitor V2 DPI 感知与 Win10/11 兼容声明
└── src/
    ├── main.rs                         # 单实例 Mutex 校验、参数解析、线程装配与消息循环入口
    ├── core/
    │   ├── mod.rs
    │   ├── model.rs                    # DeviceId, DeviceInfo, DeviceProtocol, ChargingState, AppSnapshot
    │   ├── events.rs                   # ProviderEvent, SystemEvent, UiCommand 通道消息定义
    │   ├── battery_manager.rs          # 多源状态合并、休眠保持、空闲防唤醒、热插拔防抖与低电滞回状态机
    │   └── config.rs                   # AppConfig Schema、原子文件读写与注册表开机自启管理
    ├── providers/
    │   ├── mod.rs                      # BatteryProvider Trait 定义与采集器注册表
    │   ├── bluetooth_pnp.rs            # CfgMgr32 蓝牙 PnP 属性读取 + WinRT BLE GATT 回调订阅
    │   ├── logitech_hid.rs             # 罗技 HID++ 2.0 协议解析、Overlapped I/O 事件监听与锂电电压曲线
    │   ├── gamepad.rs                  # XInput 动态加载与 PS5 DualSense / PS4 DualShock (USB/BT) 解析
    │   └── custom_hid.rs               # 未知 2.4G 设备 30 秒嗅探引擎与持久化自定义规则解析器
    ├── win32/
    │   ├── mod.rs
    │   ├── raii.rs                     # OwnedIcon / OwnedHandle / OwnedDevInfo / OwnedMenu / OwnedMutex
    │   ├── hid.rs                      # SetupAPI + HidD/HidP + Overlapped ReadFile/WriteFile 安全封装
    │   ├── power_session.rs            # WTS 锁屏通知、GetLastInputInfo、RegisterDeviceNotification 封装
    │   ├── theme_dpi.rs                # 注册表深浅色读取、显示器 DPI 查询与 DWM 圆角/亚克力属性设置
    │   └── notify.rs                   # Shell_NotifyIconW 托盘与系统通知封装（含 TaskbarCreated 支持）
    └── ui/
        ├── mod.rs
        ├── message_host.rs             # 隐藏宿主窗口与全局 Win32 消息路由
        ├── icon_renderer.rs            # Direct2D + DirectWrite + WIC 高 DPI 自适应图标绘制 -> OwnedIcon
        ├── tray_manager.rs             # 单图标聚合 / 多图标独立生命周期管理
        ├── context_menu.rs             # 原生 Win32 右键上下文菜单（含暗黑主题适配）
        ├── flyout_window.rs            # 左键弹出的无边框 DWM + Direct2D 现代设备状态卡片
        └── probe_wizard.rs             # 未知 2.4G 设备 30 秒协议嗅探向导窗口
```

---

## 6. 编译打包与质量验收标准

### 6.1 构建命令

```powershell
# 开发调试构建（带调试符号与控制台日志支持）
cargo build --target x86_64-pc-windows-msvc

# 生产单文件便携版构建（输出 target\x86_64-pc-windows-msvc\release\PowerDeck.exe）
cargo build --release --target x86_64-pc-windows-msvc

# 运行协议解析与状态机单元测试
cargo test
```

### 6.2 关键质量与验收基线

1. **资源与句柄稳定性验收**：
   * 产物 `PowerDeck.exe` 为单一可执行文件，无外部 DLL 依赖（仅链接 Windows 系统自带 DLL），体积 **< 5 MB**。
   * 后台连续运行 24 小时并高频触发图标刷新（> 1000 次），使用任务管理器 / Process Explorer 验证：**私有工作集稳定 < 10 MB**，**GDI 对象数、USER 对象数与内核句柄数无单调增长**（完全零泄漏）。
2. **协议解析单元测试覆盖**：
   * 针对罗技 HID++ 2.0（`0x1004`、`0x1000`、`0x1001`/`0x1F20` 电压插值）、DualSense/DualShock USB 与 Bluetooth 报文、通用 HID 嗅探差分过滤算法及 `BatteryManager` 低电量 `+5%` 滞回状态机与休眠保持逻辑编写无硬件依赖的纯 Rust 单元测试。
3. **系统集成人工验收清单**：
   * 验证单实例互斥（二次双击唤醒 Flyout 而非启动双进程）。
   * 验证 100% / 125% / 150% / 200% DPI 缩放及多屏切换、Windows 深浅色主题切换、`explorer.exe` 重启后托盘图标自动恢复。
   * 验证锁屏与空闲 10 分钟后停止主动轮询、热插拔 2.4G 接收器秒级识别、休眠设备保持最后电量且不误报 `0%`。
