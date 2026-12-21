<p align="center">
  <img src="assets/logo.svg" width="112" height="112" alt="DiskHash logo">
</p>

# DiskHash V1.2

Windows x64 物理磁盘**只读**哈希工具。单个 `diskhash.exe` 同时提供 GUI 与 CLI，二者共用同一套 Core（设备访问、身份复核、分区布局、哈希、任务状态、错误分类与报告）。

源码按职责分离为三个 crate：

- `diskhash-core`：设备枚举/身份复核/分区布局/只读读取/哈希/任务/报告，不依赖 UI。
- `diskhash-gui`：eframe/egui 界面，仅通过 Core 公共 API 工作。
- `diskhash-app`：可执行入口；无参数启动 GUI，其余参数交给 CLI。

## V1.2 能力

- 读取目标为 `\\.\PhysicalDriveN` 的完整容量，或 GUI 中选择的单个已识别分区。
- 仅以 `GENERIC_READ` 打开设备；不申请写权限，不调用写入/格式化/分区/卸载/锁定卷 API。
- 一次顺序读取，多算法共享：SHA-256、SHA-384、SHA-512、SHA3-256、SHA3-384、SHA3-512、SM3（不含 BLAKE3）。
- 任务创建时冻结设备快照（编号、容量、扇区、型号、厂商、序列号、PnP 实例 ID 等）；真正开始时通过实际读取句柄重读并给出 Match/Mismatch/Indeterminate 三态。可靠标识一致才 Match，可靠标识冲突即 Mismatch，只有弱字段一致时判 Indeterminate；GUI 弹窗确认后才继续，CLI 非交互默认拒绝并需显式 `--allow-indeterminate`。
- 分区 Hash 直接使用物理磁盘句柄 + 分区偏移/长度，不遍历盘符文件，不把文件系统逻辑内容当作分区原始字节。
- 分区任务开始读取前重新读取分区布局，核对编号、起始偏移、长度、分区表类型与原始类型标识；布局变化或无法复核时拒绝执行，整盘任务不受影响。
- 8 态任务生命周期（含 `Cancelling`）；同步读取在取消时等待当前 I/O 安全返回，终态前不 finalize、不产生部分摘要。
- 有上限重试（每范围最多 2 次）与按逻辑扇区对齐的有限拆分恢复；拆分在范围不大于最小恢复粒度时停止（默认 32 KiB，可选精细 4 KiB，且不小于逻辑扇区大小）。所有重试/拆分记录可审计。
- 读取错误策略可选：零填充容错模式（**默认**，仅对 Win32 23/27/30 介质读取错误记录不可读范围、向所有哈希器输入等长 `0x00` 后继续）或严格模式（恢复链用尽即任务失败，与 v1.1.1 一致）。设备断开、句柄被拒绝、未知错误码、提前 EOF 与用户取消永不零填充。GUI 底栏常驻提示当前策略，CLI 完成含零填充时返回退出码 7。
- 零填充完成的任务状态为 `CompletedWithZeroFill`，摘要明确标注为「设备可读字节 + 不可读范围的 0x00 填充」合成数据流，不等同于完好介质上的哈希。
- 只有设备实读字节与零填充字节之和严格等于目标长度时才产生完整摘要；失败/取消不生成完整摘要，不补零、不跳过、不重复。
- 单文件、自包含、离线可打开的 HTML 报告；报告 schema `1.2`，包含整盘/分区目标、设备字段、读取统计、读取错误策略与最小粒度、不可读范围表、摘要语义、错误详情、Windows 版本与一致性限制。
- GUI 报告写入/重试在后台线程执行；关窗时会等待运行中任务安全取消和资源清理；默认报告路径冲突会自动唯一化，旧报告不会被误认成本次报告。
- 任务列表支持“全部计算”顺序/并行模式：顺序严格逐个执行；并行仅在不同设备之间并发，同一设备上的任务保持排队互斥；支持“全部停止”一次性安全取消当前所有运行任务。

## 构建

工具链只使用绿色目录，不做系统级安装或全局环境变更。构建经固定包装脚本：

```bat
cd /d G:\DevWorkspace\DiskHash\dev\qoder
scripts\cargo.cmd build --release --offline
```

包装脚本默认使用 `G:\DevWorkspace\.tooling`；如需换到其它绿色工具链目录，可先设置 `DISKHASH_TOOLING`，不会修改系统环境。

产物：`G:\DevWorkspace\DiskHash\dev\qoder\target\release\diskhash.exe`。

常用检查：

```bat
scripts\cargo.cmd fmt --all -- --check
scripts\cargo.cmd clippy --workspace --all-targets --offline -- -D warnings
scripts\cargo.cmd test --offline --workspace
```

## 使用

### GUI

```bat
diskhash.exe
```

无参数启动 GUI。可刷新磁盘列表、查看身份/分区信息、选择整盘或单分区、选择算法与块大小、配置报告路径、添加多个任务、按单任务或“全部计算”执行、查看进度/ETA/取消状态、复制摘要、打开/定位/重试报告。任务运行中关闭窗口会要求先取消并等待清理。

任务列表底部提供“顺序执行/并行执行”下拉、“全部计算”和“全部停止”。完成/失败/取消的任务卡仍可直接打开报告、哈希值或详情；批量运行不会自动弹出结果窗口。“全部停止”在无任务运行时禁用，点击后等待每个任务安全返回并更新为已停止。

release 可执行文件使用 Windows GUI 子系统：双击启动不会创建或闪现控制台窗口。带 CLI 参数运行时程序会附着到父控制台（并保留重定向句柄），因此 `cmd`、PowerShell 管道和真实终端中的 `list`/`hash` 输出仍然可用。

### CLI

```bat
diskhash.exe list
diskhash.exe list --json
diskhash.exe hash --disk 2 --algorithms sha256,sha512,sm3 --report "D:\Reports\disk2.html"
diskhash.exe hash --disk "\\.\PhysicalDrive2" --algorithms sha3-256,sha3-512 --block-size-mib 16 --report ".\result.html"
diskhash.exe hash --disk 2 --algorithms sha256 --no-report --yes --quiet
diskhash.exe hash --disk 2 --algorithms sha256 --json --yes > summary.json
diskhash.exe hash --disk 2 --algorithms sha256 --no-report --yes --allow-indeterminate --quiet
```

上述重定向示例按 `cmd.exe` 语义给出。PowerShell 会把 GUI 子系统 exe 异步启动，直接 `>`/管道可能捕获不到输出；请用 `Start-Process -Wait -RedirectStandardOutput` 或 `cmd /c "diskhash.exe ... > summary.json"`。无参数双击启动仍不会闪控制台窗口。

- `--disk`：磁盘编号或完整设备路径。
- `--algorithms`：必填，逗号分隔；重复项去重。
- `--block-size-mib`：1–64 MiB，默认 8。
- `--report PATH`：HTML 报告路径；缺省时写当前目录的 `DiskHash-<任务ID>.html`；`--no-report` 明确不生成。
- `--read-error-policy`：`zero-fill`（默认）或 `strict`。
- `--min-read-unit`：坏块定位粒度（字节），默认 32768，精细模式可用 4096。
- `--json`：stdout 只输出稳定 schema `1.2` 的 JSON 摘要（进度与提示走 stderr）。
- `--yes`：跳过交互确认，仅用于自动化；不会绕过设备打开或完整性校验。
- `--allow-indeterminate`：仅非交互自动化使用；身份为 `Indeterminate` 时允许继续，仍需 `--yes`，且不能绕过 `Mismatch`。
- `--quiet`：减少进度输出，保留错误与最终状态。

CLI 本轮不暴露分区参数，默认整盘；分区目标是 GUI/Core 能力（Q10 记录于 `../../doc/dev_notes_v1.1.md`）。设备枚举失败不再授予“直接打开并跳过身份复核”的兼容路径，而是进入同一三态判定。

完整参数说明见 [docs/CLI.md](docs/CLI.md)。

## 退出码

| 码 | 含义 |
| --- | --- |
| 0 | 完整成功（哈希完成且报告未失败） |
| 1 | 通用错误 |
| 2 | 参数错误 |
| 3 | 设备枚举/打开/容量/权限或身份复核失败 |
| 4 | 读取失败、提前 EOF、设备断开 |
| 5 | 用户取消 |
| 6 | 哈希成功但报告写入失败 |
| 7 | 完成但含零填充（摘要对应合成数据流） |

## 安全边界

详见 [docs/SECURITY.md](docs/SECURITY.md)。要点：

- 读取物理磁盘通常需要管理员权限；程序**不主动请求提权**，也没有 `requireAdministrator` manifest。顶栏权限 chip 根据当前进程 token 的真实 `TokenElevation` 显示“管理员权限”或“未提升权限”；以管理员身份启动后为真，普通双击时为未提升并给出提示。
- 读取期间若磁盘被其它程序或系统写入，得到的摘要不能代表任何稳定镜像；报告明确说明这一限制。
- 结果是读取时刻实际返回字节序列的摘要，不是签名，也不证明磁盘健康或构成取证证据链。
- `PhysicalDriveN` 编号不是稳定身份；任务开始后固定使用验证时打开的句柄。
- SM3 遵循 GB/T 32905-2016，不是 NIST FIPS 批准算法；本程序未通过 FIPS 140 验证。

## 目录

```text
crates/diskhash-core/   业务核心
crates/diskhash-gui/    前端 GUI
crates/diskhash-app/    可执行入口与 CLI
docs/                   使用说明、安全边界、依赖与变更记录
scripts/cargo.cmd       使用 .tooling 的构建包装脚本
```

## 文档与证据

- [CLI 参数说明](docs/CLI.md)
- [安全边界与使用限制](docs/SECURITY.md)
- [依赖与许可证](docs/DEPENDENCIES.md)
- [变更记录](docs/CHANGELOG.md)
- 内部验证记录、覆盖矩阵、报告样例和验收截图已归档到 `../../archive/dev-qoder-evidence/`。

## 版本

- 应用版本：1.2.1
- 报告 schema：1.2
- CLI JSON 摘要 schema：1.2（`list --json` 仍为 1.1，结构未变）
- Release 构建不启用 `mock`/`screenshot` feature
