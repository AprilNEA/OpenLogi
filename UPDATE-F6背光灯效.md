# OpenLogi 更新说明：K868 背光灯效功能

> 更新日期：2027-01-01
> 适用设备：罗技 Signature Mechanical K868（型号 ab39a）
> 本版本为本地定制版，基于上游 AprilNEA/OpenLogi 修改。

---

## 一、这次更新带来了什么

### 1. 新增：F6 一键切换背光灯效 ✨
按 **Fn + F6**（或直接 F6，需关闭 Fn 锁）即可在 6 种灯效间循环切换，和罗技官方 Options+ 的体验一致：

| 灯效编号 | 模式 |
|---|---|
| 0 | 静态 |
| 2 | 呼吸 |
| 3 | 对比 |
| 4 | 随动 |
| 5 | 随机 |
| 6 | 波浪 |

- OpenLogi 会自动给带背光的键盘绑定 F6 键，无需手动配置。
- 灯效切换为"易失性"写入（不落盘），与固件原生行为一致。

### 2. 新增：灯效切换的屏幕悬浮提示（OSD）📺
按 F6 切换灯效时，屏幕会弹出小卡片显示当前模式（如「灯效：呼吸」），样式与原有的背光亮度提示一致，约 1.5 秒后自动消失。

- 中文界面显示「灯效：呼吸」，英文界面显示 "Lighting effect: Breathing"。
- 繁体中文（zh-TW / zh-HK）也已同步支持。

### 3. 修复：0x1982 背光协议 v4 解析报错 🐛
K868 的背光功能走的是 HID++ `0x1982` **v4** 版本，OpenLogi 原来按 v3 解析，遇到未知状态值（如 6）直接报错。现已：

- 兼容 v3 / v4 两种协议版本，未知值不再导致读取失败；
- v4 写入时不再误碰模式位，避免破坏固件状态。

### 4. 修复：屏幕提示程序（overlay）启动即崩溃 🐛
旧版 `openlogi-overlay.exe` 只懂 IPC 协议 v47，与新 agent（v49）版本不配对，导致每次启动约 40ms 就退出，亮度提示也从未显示过。本次：

- IPC 协议版本 **v49 → v50**（`BacklightObservation` 新增 `effect` 字段）；
- agent 与 overlay 重新编译后版本配套，overlay 现已稳定驻留。

---

## 二、代码改动清单

| 文件 | 改动 |
|---|---|
| `crates/openlogi-core/src/binding/action.rs` | 新增 `CycleBacklightEffect` 动作（追加在枚举末尾，保持序列化兼容） |
| `crates/openlogi-core/src/binding/effect.rs` | 新动作对应的展示分支 |
| `crates/openlogi-hidpp/src/feature/backlight.rs` | `0x1982` v4 解析容错（未知状态/灯效值不再报错） |
| `crates/openlogi-device/src/write/backlight.rs` | 读取按版本分支；v4 写入不碰模式位；新增 `cycle_backlight_effect_on` |
| `crates/openlogi-device/src/write.rs` / `lib.rs` | 导出新函数 |
| `crates/openlogi-agent-core/src/hardware.rs` | 新增 `cycle_backlight_effect_in_background`（带完成回调上报灯效编号） |
| `crates/openlogi-agent-core/src/backlight_overlay.rs` | 新增 `show_effect`：发布带灯效编号的悬浮提示 |
| `crates/openlogi-agent-core/src/watchers/keyboard.rs` | 拦截 F6（CID 0x01b1）触发灯效循环；经 mpsc 通道上报结果 |
| `crates/openlogi-agent-core/src/orchestrator/keyboard.rs` | 给带背光键盘自动绑定 F6 |
| `crates/openlogi-agent-core/src/runtime.rs` | 动作分发加 `CycleBacklightEffect` 分支 |
| `crates/openlogi-ipc/src/ipc.rs` | `BacklightObservation` 加 `effect: Option<u8>` 字段；协议 v49→v50 |
| `crates/openlogi-agent/src/startup.rs` / `lifecycle.rs` | 把键盘上报通道接到 overlay 管理器 |
| `crates/openlogi-overlay/src/backlight.rs` | 渲染「灯效：模式名」卡片；未知编号回退显示数字 |
| `crates/openlogi-overlay/src/ipc.rs` | 适配新字段 |
| `crates/openlogi-ui/locales/{en,zh-CN,zh-TW,zh-HK}.toml` | 新增 7 个灯效词条 |

---

## 三、部署情况

| 文件 | 状态 |
|---|---|
| `openlogi-agent.exe` | 已替换为新编译版本 |
| `openlogi-overlay.exe` | 已替换为新编译版本 |
| `bin\openlogi.exe` | 已替换（支持 `diag hidpp` 调试命令） |

原版备份位于安装目录下：`backup-original-20270101\`
（含 `openlogi-agent.exe.bak`、`openlogi.exe.bak`、`openlogi-overlay.exe.bak`）

**回滚方法**：退出 OpenLogi 后，把备份文件夹里的 `.bak` 文件改回原名，覆盖回安装目录即可。

---

## 四、验证结果

- 自动化测试全部通过：agent-core 1026 个、IPC 54 个、overlay 78 个、agent 150 个
- 真机验证：
  - `backlight status` 读取正常（level=4/7），不再报错
  - Fn+F6 灯效循环切换正常
  - 灯效切换时屏幕悬浮提示正常弹出
  - agent 重启后 overlay 稳定驻留，不再崩溃

---

## 五、已知限制

1. **GUI 桌面程序（OpenLogi.exe）未重建**：设置界面里新的「切换灯效」动作可能显示为未知条目，不影响实际功能。
2. **直接按 F6 需先关闭 Fn 锁**（Fn+Esc 切换）；当前 Fn+F6 组合始终可用。
3. 灯效切换不写入持久化配置，断电重连后回到固件默认灯效（与官方行为一致）。
4. 请勿与罗技 Options+ 同时运行，两者会抢占键盘。
