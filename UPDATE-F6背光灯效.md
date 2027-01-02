# OpenLogi 更新说明：K868 背光灯效功能

> 更新日期：2027-01-02（最终审查修复版 + 熄灭延时修复；首次构建 2027-01-01，2027-01-02 重新编译并部署）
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

- OpenLogi 会自动给带背光的键盘绑定 F6 键，无需手动配置。在界面里把该键选为「原生功能」会记录这个选择，之后界面与后台都不再绑定或接管 F6，交还固件自带的切换功能。
- 灯效切换为"易失性"写入（不落盘），与固件原生行为一致。
- 全局 F1–F12 绑定不会吞掉该键：`CycleBacklightEffect` 需要触发它的键盘，界面不会把它作为全局功能键提供。

### 2. 新增：灯效切换的屏幕悬浮提示（OSD）📺
按 F6 切换灯效时，屏幕会弹出小卡片显示当前模式（如「灯效：呼吸」），样式与原有的背光亮度提示一致，约 1.5 秒后自动消失。

- 中文界面显示「灯效：呼吸」，英文界面显示 "Lighting effect: Breathing"。
- 繁体中文（zh-TW / zh-HK）及全部 24 个语言文件均已补齐灯效提示与动作名词条。

### 3. 修复：0x1982 背光协议 v4 解析报错 🐛
K868 的背光功能走的是 HID++ `0x1982` **v4** 版本，OpenLogi 原来按 v3 解析，遇到未知状态值（如 6）直接报错。现已：

- 兼容 v3 / v4 两种协议版本，未知状态/灯效值不再导致读取失败；
- v4 写入时保持模式位为空（实测固件会拒绝带模式位的写入），避免破坏固件状态。

### 4. 修复：屏幕提示程序（overlay）启动即崩溃 🐛
旧版 `openlogi-overlay.exe` 只懂 IPC 协议 v47，与新 agent（v49）版本不配对，导致每次启动约 40ms 就退出，亮度提示也从未显示过。本次：

- IPC 协议版本 **v49 → v50**（`BacklightObservation` 用 `display: BacklightDisplay` 取代 `visible`/`effect`，明确隐藏、亮度条、灯效三种状态）；
- agent 与 overlay 重新编译后版本配套，overlay 现已稳定驻留。

### 5. 修复：主界面程序（GUI）协议不配对、无法从任务栏打开 🐛
原装的 `OpenLogi.exe` 还停在协议 v47，双击任务栏图标后窗口起不来。本次：

- 主界面按同一份源码重新编译（协议 v50，与 agent/overlay 配套），设置界面里「切换灯效」动作正常显示；
- 主界面现在**自己把日志写入文件**（`~/.local/state/openlogi/desktop.*.log`），不再依赖父进程的日志通道，任务栏启动、开机启动的实例同样有日志可查；
- agent 从任务栏拉起主界面时改为**干净句柄启动**（不继承设备句柄、IPC 管道和日志文件），并在日志里记录主界面进程的退出码，方便日后排查。

### 6. 排查结论：防病毒软件的拦截提示 ⚠️
定制版程序没有官方签名，360 安全卫士等杀软可能对 `openlogi-agent.exe` 弹出拦截提示（尤其它拉起主界面/屏幕提示时）。**这是未签名软件的正常待遇，不是病毒**——在弹窗上点「允许程序运行」即可。

### 7. 修复：设置「熄灭延时」点击后不生效 🐛
2027-01-02 傍晚发现界面里点 5 秒 / 10 秒等熄灭延时档位没有反应，桌面日志报 `WriteBacklight ... InvalidArgument`。根因是 K868 的 v4 固件 `getBacklightConfig` 实际沿用标准（v3）报文布局，之前的“v4 新布局”解析把字段整体错位了两位：

- 熄灭延时被读成 6400 秒（实际是 30 秒），所以界面提示“不在这些档位中”；
- 当前亮度被读成 `0x7d`（125），写回时固件判定参数非法直接拒绝。

现已改为所有版本统一按标准布局解析，并已实测：

- 界面档位正确高亮 30 秒，不再出现 6400 秒提示；
- 向键盘写入 10 秒延时成功并回读一致（验证后已恢复原 30 秒）；
- 亮度 / 延时写入仍保持模式位为空（实测带模式位的写入会被固件以 InvalidArgument 拒绝）。

---

## 二、代码改动清单

| 文件 | 改动 |
|---|---|
| `crates/openlogi-core/src/binding/action.rs` | 新增 `CycleBacklightEffect` 动作（追加在枚举末尾，保持序列化兼容） |
| `crates/openlogi-core/src/binding/effect.rs` | 新动作归为 `Effect::AgentSide`（设备侧动作，不是 `Effect::None`） |
| `crates/openlogi-hidpp/src/feature/backlight.rs` | `0x1982` v4 的 `getBacklightConfig` 按标准布局解析（不再套用错位的“v4 布局”）；未知状态/灯效值容错 |
| `crates/openlogi-device/src/write/backlight.rs` | v4 控件只提供实测可用的亮度与时长，写入保持模式位为空；新增 `cycle_backlight_effect_on`，写入前做 `0x0003` unit ID 预检 |
| `crates/openlogi-device/src/write.rs` / `lib.rs` | 导出新函数 |
| `crates/openlogi-agent-core/src/hardware.rs` | 新增 `cycle_backlight_effect_in_background`，走共享 `WriteOrder` 顺序票；确认生效后以 `info!` 记录灯效 |
| `crates/openlogi-agent-core/src/backlight_overlay.rs` | 新增 `show_effect`；所有显示变化统一走 `transition`（新 generation、仅可见状态排过期定时器、拒绝过期/已隐藏的过期），发布 `BacklightDisplay` |
| `crates/openlogi-agent-core/src/runtime.rs` | 通过 `CycleBacklightSink` 把动作执行器解析出的循环请求连同来源会话交回当前键盘 watcher；短按与长按共用同一按键路径 |
| `crates/openlogi-agent-core/src/orchestrator/shared_handles.rs` | 新增共享背光顺序 `backlight_order` 与循环转发器 `backlight_cycles` |
| `crates/openlogi-agent-core/src/watchers/keyboard.rs` | 不再拦截 F6 的 `ButtonDown`；排队中的循环携带来源 `HidppSessionId`，只有该会话仍占用槽位时才按它的 route、unit ID 写入，并且只由仍占用槽位的会话发布灯效回报 |
| `crates/openlogi-agent-core/src/orchestrator/keyboard.rs` | 用共享软件默认规则给带背光键盘绑定 F6（`0x01b1`），尊重 `native_buttons` 退出选项（没有别的绑定时不发布捕获会话），并填充 `unit_id` |
| `crates/openlogi-core/src/config/device.rs` / `config/identity.rs` / `bindings.rs` | `DeviceConfig::native_buttons` 退出记录；`button_bindings_for_with_software_defaults` 供 agent 与桌面端共用 |
| `crates/openlogi-ipc/src/ipc.rs` / `tests/wire_format.rs` | `BacklightObservation.display: BacklightDisplay`；协议 v49→v50；线格式断言补齐隐藏/亮度/灯效三态及新动作 `"46"` |
| `crates/openlogi-agent/src/startup.rs` / `lifecycle.rs` | 把键盘上报通道接到 overlay 管理器，并装配共享背光句柄 |
| `crates/openlogi-agent/src/tray_windows.rs` | 任务栏拉起 GUI 改为干净句柄启动（`Stdio::null`），并记录子进程退出码 |
| `crates/openlogi-desktop/src/main.rs` + `Cargo.toml` | 主界面新增每日文件日志（`tracing-appender`，与 agent 同一套目录） |
| `crates/openlogi-overlay/src/backlight.rs` | 按 `BacklightDisplay` 渲染：灯效卡片、亮度条、隐藏时不画；未知编号回退显示数字 |
| `crates/openlogi-overlay/src/ipc.rs` | 适配 `display`（后台失联时以 `Hidden` 关闭提示） |
| `crates/openlogi-ui/locales/*.toml`（24 个） | 新增 7 个灯效提示词条与「切换灯效」动作名 |
| `docs/CONFIGURATION.md`、`docs/USAGE.md`、`README.md` | 补充 F6 默认绑定、覆盖方式与易失性说明 |

---

## 三、部署情况

安装目录：`%LocalAppData%\Programs\OpenLogi\`。2027-01-02 15:47 已用提交 `654d830e` 重新编译并替换以下四个程序（含 PR #3038 全部审查修复），部署文件与新编译产物逐字节校验一致：

| 文件 | 状态 |
|---|---|
| `openlogi-agent.exe` | 已替换为 2027-01-02 新编译版本（25.1 MB，含任务栏启动修复） |
| `openlogi-overlay.exe` | 已替换为 2027-01-02 新编译版本（15.4 MB） |
| `OpenLogi.exe` | 已替换为 2027-01-02 新编译版本（46.4 MB，协议 v50 + 文件日志） |
| `bin\openlogi.exe` | 已替换为 2027-01-02 新编译版本（12.4 MB，支持 `diag hidpp` 调试命令） |

2027-01-02 19:01 再次部署“熄灭延时”修复：重新编译并替换了 `openlogi-agent.exe`（19:01）与 `bin\openlogi.exe`（18:58）；`OpenLogi.exe`、`openlogi-overlay.exe` 本次无代码变化，与已装文件逐字节一致。

备份：
- `backup-original-20270101\`：最初的原版程序（4 个 `.bak`）
- `backup-20270101-build\`：2027-01-01 的定制构建（`OpenLogi-gui.exe.bak`、`openlogi-agent.exe.bak`、`openlogi-overlay.exe.bak`、`openlogi-cli.exe.bak`）

**回滚方法**：退出 OpenLogi 后，把对应备份文件夹里的 `.bak` 文件覆盖回安装目录即可（`OpenLogi-gui.exe.bak` 对应 `OpenLogi.exe`，`openlogi-cli.exe.bak` 对应 `bin\openlogi.exe`）。开机自启动项（`HKCU\...\Run` 的 `OpenLogiAgent`）未改动。

---

## 四、验证结果

- 最终构建（提交 `654d830e`）自动化验证：
  - `cargo fmt --all -- --check` 通过
  - `cargo clippy --workspace --all-targets -- -D warnings` 0 报错
  - `cargo test --workspace` 48/48 个测试组全部通过（5057 个用例，0 失败）
  - Greptile 对 PR #3038 最终复审 5/5（"no outstanding findings"），全部审查讨论已解决
- PR #3038 审查修复内容：全局功能键绑定不再吞键；排队中的循环绑定来源会话；「原生功能」退出记录持久化并在界面与后台生效；测试等待加超时；`BacklightDisplay` 显式状态枚举；修正文档里固件循环灯效的描述；Actions Ring 槽位经激活后仍保留开环键盘的捕获会话
- 2027-01-02 新版本部署后检查：
  - `openlogi-agent.exe` 正常启动并自动拉起 `openlogi-overlay.exe`，overlay 持续驻留（不再因协议不配对退出）
  - `bin\openlogi.exe backlight status` 正常读取 K868（level=5/7）
  - agent 日志显示键盘按键捕获会话已建立
  - 主界面（`OpenLogi.exe`）本次未自动拉起，需双击任务栏图标复测
- 2027-01-02 19:01 熄灭延时修复后实测：
  - `backlight status` 显示 `duration=30s`（不再是 6400 秒）
  - `backlight duration 10` 写入成功，回读为 `duration=10s`
  - 随后 `backlight duration 30` 恢复原值，回读一致
- 真机验证（2027-01-01 首次定制构建时由用户确认）：
  - `backlight status` 读取正常（level=4/7），不再报错
  - Fn+F6 灯效循环切换正常
  - 灯效切换时屏幕悬浮提示正常弹出
  - agent 重启后 overlay 稳定驻留，不再崩溃
  - 双击任务栏图标可正常打开主界面窗口
  - 关闭 OpenLogi 后台后，键盘固件原生的 Fn+F6 灯效切换依然可用（说明该功能以固件为准，软件层提供的是提示与接管）

---

## 五、已知限制

1. **直接按 F6 需先关闭 Fn 锁**（Fn+Esc 切换）；当前 Fn+F6 组合始终可用。
2. 灯效切换不写入持久化配置，断电重连后回到固件默认灯效（与官方行为一致）。
3. 请勿与罗技 Options+ 同时运行，两者会抢占键盘。
4. **防病毒软件可能拦截**：程序无官方签名，360 等杀软弹窗时点「允许程序运行」。部分杀软的"信任区"无法添加 AppData 下的目录，逐次允许即可。
5. **更新设置已确认安全**：OpenLogi 默认只检查更新、不自动安装（`auto_install_updates = false`）。新版弹窗时点「暂不」即可保住定制功能；若要升级新版，请先合并主仓库改动并重新编译，直接安装官方新版会覆盖本定制版。
