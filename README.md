# PowerDeck

Windows 10/11 轻量级无线外设任务栏电量监控工具（纯 Rust + Win32 + Direct2D/DirectWrite，单文件便携运行，无需安装厂商驱动软件）。

## 支持的设备与协议

| 类别 | 采集器 | 覆盖设备 / 协议 |
| :--- | :--- | :--- |
| **标准蓝牙 / BLE** | `BluetoothPnpProvider` | Windows 经典蓝牙 HFP 与 BLE 电量服务（AirPods、Sony WH/WF、Bose、Marshall、漫步者、Galaxy Buds、蓝牙键鼠、手写笔等），支持可选 WinRT BLE GATT (`0x180F`/`0x2A19`) 实时订阅 |
| **罗技 2.4G** | `LogitechHidProvider` | Unifying / Logi Bolt / LIGHTSPEED 接收器与直连（VID `0x046D`），支持 **HID++ 2.0**（`0x1004` / `0x1000` / `0x1001` / `0x1F20`）与老款 **HID++ 1.0**（寄存器 `0x0D` / `0x07`），Overlapped I/O 实时事件监听 |
| **雷蛇 2.4G** | `RazerHidProvider` | 主流雷蛇无线鼠标、键盘与 HyperPolling 接收器（VID `0x1532`：Viper Ultimate / V2 Pro / V3 Pro / V3 HyperSpeed / Mini SE、DeathAdder V2/V3 Pro / HyperSpeed、Basilisk Ultimate / V3 Pro / X HyperSpeed、Orochi V2、Cobra Pro、Naga Pro / V2 Pro、Pro Click、BlackWidow V3 Pro / Mini、DeathStalker V2 Pro / TKL、Pro Type Ultra） |
| **赛睿无线耳机** | `SteelSeriesHidProvider` | SteelSeries Arctis 7 / 7 (2019) / 7+ / 7P+ / 7X+ / 1 Wireless / 9 / Nova 7 / Nova 7P / Nova 7X / Nova 5（VID `0x1038`） |
| **海盗船无线耳机** | `CorsairHidProvider` | Corsair Void / Void Pro / Void Elite / HS70 / HS70 Pro Wireless（VID `0x1B1C`） |
| **雷柏 2.4G** | `RapooHidProvider` | 雷柏 2.4G 无线键鼠（VID `0x24AE`，VT3 V2 / VT3 Max / VT7 / VT9 等） |
| **游戏手柄** | `GamepadProvider` | **Xbox**（XInput 槽位 0–3）、**PlayStation**（PS5 DualSense / DualSense Edge、PS4 DualShock 4 v1/v2 与无线适配器，支持 USB & 蓝牙完整报文自动激活）、**Nintendo Switch**（Pro Controller、Joy-Con L/R、Charging Grip、SNES / N64 手柄） |
| **通用标准 HID** | `StandardHidBatteryProvider` | 自动解析任何符合 USB-IF 标准 HID 电池描述符（`UsagePage 0x0006:0x0020` Battery Strength / `0x0085:0x0066` RemainingCapacity）的无线外设（Microsoft / Surface、Keychron、NuPhy、Apple Magic HID、Dell、HP、Lenovo、Wacom、HyperX、Jabra 等） |
| **未知 2.4G 外设** | `CustomHidRuleProvider` | 内置 30 秒通用 HID 协议嗅探向导，自动对比过滤恒定/抖动字节并持久化自定义解析规则 |

## 核心特性

- **原生零重型依赖**：纯 Win32 + Direct2D / DirectWrite / WIC，Release 单文件体积小、常驻内存低
- **任务栏集成**：支持托盘单图标聚合 / 多图标独立模式、任务栏嵌入条、Direct2D Flyout 设备卡片、明暗主题与 Per-Monitor V2 DPI 自适应
- **省电与体验优化**：设备休眠保留最后电量（Sleep Retention）、锁屏/睡眠/空闲自动暂停主动轮询（Idle Guard）、低电量 +5% 滞回防抖通知、USB/蓝牙热插拔防抖感知

## 构建与运行

```powershell
# 运行单元测试
cargo test

# Release 单文件编译
cargo build --release
```

编译产物位于 `target/release/PowerDeck.exe`，传入 `--debug` 参数可启用诊断日志。
