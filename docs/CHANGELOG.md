# 变更记录

## 1.1.1 — 2026-12-12

### 修复

- 任务列表：任务运行期间新增或手动启动的任务现在进入待办队列，前一个任务结束后按列表顺序自动启动；队列卡片显示「待办」并可「移出待办」。此前运行期间所有单卡启动按钮禁用，新任务无法排队。
- 报告：哈希结果表的标准列不再附带说明性注释，SM3 直接显示 `GB/T 32905-2016`。

### 变更

- 应用版本升至 1.1.1；报告 schema 与 CLI JSON schema 保持 1.1。
- HTML 报告改为紧凑排版：字段改为多列网格，设备信息与读取统计并排，页眉与状态栏压缩，摘要表合并摘要长度列。样例报告在 1320px 视口下整页高度由 3611px 降至 1472px。

### 验证

- App 3 + Core 64 + GUI 9，合计 76 个测试通过；fmt/clippy/release build 通过。
- mock 后端实机验证：有任务运行时新增任务显示「待办」，前一个任务结束后自动开始计算。

## 1.1.0 — 2026-12-05

### 新增

- 分区布局读取（GPT/MBR）、分区信息展示、分区选择/切换/取消与分区原始字节范围 Hash。
- 设备身份三态复核（Match/Mismatch/Indeterminate），任务开始前重读身份字段和设备长度。
- `Cancelling` 状态与完整取消生命周期；终态前释放句柄并等待当前同步 I/O 安全返回。
- 有上限读取重试与按逻辑扇区对齐的有限范围拆分；错误分类、重试/拆分审计记录。
- 报告 schema 1.1：整盘/分区目标、分区元数据、实际读取偏移、读取耗时、平均吞吐、Windows 版本、一致性限制、报告导出状态。
- GUI 报告后台重试、关窗等待清理、报告路径唯一化、旧报告防护、结果目标范围行和 mock 分区语义。
- 正式 logo：exe 资源图标、GUI 窗口图标、标题栏 logo 与 README 展示。

### 修复

- 修复旧 GUI 分区探测 IOCTL 功能码（`0x002C` → `0x0014`，`0x700B0` → `0x70050`）。
- 修复重新计算沿用旧结果/报告状态的问题。
- 修复报告重试阻塞 UI 线程的问题。
- 修复底栏目标文案与所选分区不一致的问题。
- 修复 Mock 注入入口被编入 release 的风险：Core/GUI mock 均由测试 feature 门控。
- P1-1：设备身份改为严格三态判定；序列号/PnP 实例 ID 等可靠标识才可判 Match，弱字段 only 判 Indeterminate；GUI 启动前弹窗确认，CLI 非交互默认拒绝并新增 `--allow-indeterminate`。
- P1-2：分区任务开始前重新读取分区布局，核对编号、偏移、长度、分区表类型和原始类型标识；无法复核或已变化时拒绝读取。
- P1-3：CLI 设备枚举失败不再跳过身份复核，而是以缺少可靠标识的快照进入同一三态判定。

### 变更

- 应用版本升至 1.1.0；CLI JSON 与 HTML 报告 schema 升至 1.1。
- GUI 直接消费 `diskhash-core` 正式类型，删除临时契约镜像与 GUI 侧分区探测。
- `TaskResult` 增加 `identity`、`target`、`partition`、`read_duration_ms`。
- `PartitionInfo` additive 增加 `partition_table_style`、`partition_type_id`；`IdentityCheckResult` 增加 `reliable_fields`。
- `ReadErrorRecord` 增加 `error_class`、`split`。

### 验证

- Core 54 个测试、GUI 7 个测试通过；fmt/clippy/release build 通过。
- 真实磁盘枚举与真实分区布局读取通过。
- 64 MiB VHD 的 SHA-256/SM3 与真实分区的 SHA-256 独立交叉验证均通过。
- 未完成的 SATA/USB/4Kn/>2TiB/热插拔/性能基线等见项目内部验证记录。

### 用户实测反馈修复（同日）

- 无控制台闪窗：release 切换为 Windows GUI 子系统；CLI 参数路径附着父控制台并保留重定向句柄。
- 分区卡去冗余：过滤 Windows 默认 GPT 英文类型名，保留中文类型和用户自定义名称。
- 标签布局：物理磁盘列表预留固定 badge 区，首 badge 左缘跨行一致；文字按字形包围盒在框内水平/垂直居中。
- 新增任务列表“全部计算”：顺序执行一次一个；并行执行跨设备并发、同设备排队，遵守既有互锁。
- 新增“全部停止”：无运行任务时禁用，运行时可安全取消全部活动任务并清空等待队列，不会在停止过程中启动下一个任务。
- 管理员权限审计：release 无 manifest/`requireAdministrator`，权限 chip 来自真实 token `TokenElevation`；不主动提权。
