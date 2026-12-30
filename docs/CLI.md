# DiskHash 1.2 CLI 说明

同一份 `diskhash.exe`：

- 无参数：启动 GUI。
- `list` / `hash` 子命令：CLI 模式。
- `--help` / `--version`：只输出帮助或版本，不启动 GUI。

release 采用 Windows GUI 子系统（无自带控制台）。带参数运行时程序会附着到父控制台并保留原有 stdout/stderr/stdin 重定向句柄；在 `cmd` 重定向、`Start-Process -RedirectStandardOutput` 和真实终端中可正常使用 CLI。PowerShell 对 GUI 子系统可执行文件采用异步启动，直接使用 `>`/管道可能不等待且捕获不到输出；自动化脚本请改用 `Start-Process -Wait -RedirectStandardOutput` 或 `cmd /c`。双击无参数启动不会闪出控制台窗口。

```text
diskhash.exe list [--json]
diskhash.exe hash --disk <DISK> --algorithms <LIST> [--block-size-mib <MIB>]
                  [--read-error-policy <POLICY>] [--min-read-unit <BYTES>]
                  [--report <PATH> | --no-report] [--json] [--yes]
                  [--allow-indeterminate] [--quiet]
                  [--allow-same-disk-report] [--overwrite-report]
```

## list

列出 Windows 当前识别到的物理磁盘。字段包括设备路径、编号、型号、厂商、序列号、容量、逻辑/物理扇区大小、总线类型、设备类型、是否可移动、是否为系统盘。信息不完整时 `info_status` 为 `partial`，`info_note` 说明原因。

`--json` 输出稳定 schema `1.1`：

```json
{
  "schema_version": "1.1",
  "disks": [
    {
      "device_number": 2,
      "device_path": "\\\\.\\PhysicalDrive2",
      "interface_path": "\\\\?\\...",
      "model": "Virtual Disk",
      "vendor": "Msft",
      "serial": null,
      "size_bytes": 21474836480,
      "logical_sector_size": 512,
      "physical_sector_size": 4096,
      "bus_type": "File Backed Virtual",
      "device_type": 0,
      "removable": false,
      "is_system_disk": false,
      "info_status": "complete",
      "info_note": null
    }
  ]
}
```

## hash

| 参数 | 说明 |
| --- | --- |
| `--disk <DISK>` | 必填。磁盘编号（如 `2`）或完整设备路径（如 `\\.\PhysicalDrive2`）。 |
| `--algorithms <LIST>` | 必填。逗号分隔：`sha256`、`sha384`、`sha512`、`sha3-256`、`sha3-384`、`sha3-512`、`sm3`；重复项去重。 |
| `--block-size-mib <MIB>` | 单次读取量（GUI 术语，CLI 参数名保持 `--block-size-mib`），1–64 MiB，默认 8。实际 I/O 按逻辑扇区对齐，但哈希输入严格等于目标字节，不补零、不重复。 |
| `--read-error-policy <POLICY>` | 不可读范围的处理策略：`zero-fill`（**默认**，记录不可读范围，向所有哈希器输入等长 `0x00` 后继续）或 `strict`（恢复链用尽后任务失败）。 |
| `--min-read-unit <BYTES>` | 坏块定位粒度，默认 32768（32 KiB），精细模式可用 4096。实际粒度不会小于设备逻辑扇区大小；允许范围 1–67108864。 |
| `--report <PATH>` | 生成 HTML 报告到指定路径。未指定且未指定 `--no-report` 时，在当前目录生成 `DiskHash-<任务ID>.html`。 |
| `--no-report` | 明确不生成报告，与 `--report` 互斥。 |
| `--json` | stdout 只输出机器可读摘要；报告仍按 `--report`/默认规则生成。 |
| `--yes` | 跳过开始任务前的人工确认。stdin 不是终端且未给出 `--yes` 时以参数错误退出，避免自动化环境挂起。**不会跳过设备身份复核。** |
| `--allow-indeterminate` | 仅在非交互模式下生效：当身份判定为 `Indeterminate` 时允许继续；仍需同时给出 `--yes`。交互模式下始终显示专用确认提示，本标志不会代替该提示。 |
| `--quiet` | 关闭进度行，保留错误和最终结果。 |
| `--allow-same-disk-report` | 允许报告位置或 stdout/stderr 重定向目标位于被测物理盘。**默认拒绝执行计算**（退出码 9），因为写入会改变被测盘内容，使本次与后续摘要都不可信。 |
| `--overwrite-report` | 允许覆盖已存在的报告文件。**默认拒绝执行计算**（退出码 10），因为覆盖会销毁上一次报告。 |

**目标范围**：CLI 本轮只支持整盘，`HashTaskConfig.partition=None`；GUI 支持整盘或单个已识别分区。该取舍记录于 `../../../doc/dev_notes_v1.1.md` 的 Q10。

### 设备身份三态

CLI 与 GUI 共用 Core 的同一套判定：

- `Match`：序列号或 PnP 实例 ID 等可靠标识存在且一致；
- `Mismatch`：任一可比较的可靠标识不一致（弱字段冲突同样拒绝），任务不执行；
- `Indeterminate`：可靠标识缺失、不完整或无法比较。交互模式打印「无法可靠验证当前磁盘与任务创建时的设备身份，是否仍要继续？」并等待确认；非交互模式默认拒绝，只有显式传入 `--allow-indeterminate` 才继续。

任务创建时尽可能记录编号、容量、逻辑/物理扇区、型号、厂商、序列号、PnP 实例 ID 等快照；任务真正开始时通过实际打开的只读句柄重读并比较。枚举失败不会跳过复核：CLI 会以缺少可靠标识的快照进入三态判定，因而通常是 `Indeterminate`。确认或拒绝的结果与依据写入 `identity` 元数据和日志。

### 输出分流

- **stdout**：最终人类可读结果，或 `--json` 的 JSON 摘要。
- **stderr**：设备横幅、算法、报告路径、警告（系统盘/未提权）、进度行（仅 stderr 为终端且未 `--quiet`）、读取错误事件、不可读范围逐条记录、短读与读取恢复汇总、报告写入状态。
- 进度只使用 `\r` 覆盖同一行；重定向 stdout 不会混入控制字符。

### JSON 摘要（schema 1.2）

```json
{
  "schema_version": "1.2",
  "exit_code": 0,
  "task_id": "DH-20261205-065413-a21d9241",
  "state": "completed",
  "device": { "...": "DeviceSnapshot" },
  "hashes": [
    {
      "algorithm": "SHA-256",
      "digest_hex": "36bf...188f",
      "digest_bits": 256,
      "complete": true
    }
  ],
  "bytes_read": 67108864,
  "bytes_zero_filled": 0,
  "total_bytes": 67108864,
  "block_size": 1048576,
  "read_calls": 64,
  "read_errors": [],
  "read_errors_omitted": 0,
  "unreadable_ranges": [],
  "read_error_policy": "strict",
  "min_read_unit": 32768,
  "failure": null,
  "started_at": "2026-12-05T06:54:13Z",
  "finished_at": "2026-12-05T06:54:13Z",
  "identity": {
    "verdict": "indeterminate",
    "reasons": ["没有可比较的可靠标识（序列号/PnP 实例 ID）；弱字段不足以确认设备身份", "身份不确定，已获得显式确认，继续执行"],
    "reliable_fields": []
  },
  "target": { "start_offset": 0, "length": 67108864 },
  "partition": null,
  "read_duration_ms": 180,
  "report": { "status": "not_requested" }
}
```

顶层字段说明：

| 字段 | 说明 |
| --- | --- |
| `schema_version` | 固定为 `1.2`。 |
| `identity` | 设备身份复核的 `verdict`（`match`/`mismatch`/`indeterminate`）、`reasons` 与 `reliable_fields`；即使枚举失败也会给出三态判定，不会为 `null`。 |
| `target` | 本次实际目标范围：整盘 `start_offset=0`；分区来自 `PartitionInfo`。 |
| `partition` | 分区任务的分区元数据；整盘为 `null`。 |
| `read_duration_ms` | 读取/哈希 pass 的耗时，不含报告写出；报告的平均吞吐以此计算。 |
| `bytes_read` | 设备实际返回的字节数。 |
| `bytes_zero_filled` | 以 `0x00` 填充参与摘要的字节数；严格模式下恒为 0。 |
| `read_error_policy` | 本次运行生效的策略：`strict` 或 `zero_fill_and_continue`（旧拼写 `zero_fill_continue` 仍可反序列化）。 |
| `min_read_unit` | 本次运行生效的坏块定位粒度（已按逻辑扇区大小抬升）。 |
| `read_errors` | 每次重试/短读/拆分记录，含 `offset`、`requested_bytes`、`actual_bytes`、`win32_code`、`message`、`retries`、`fatal`、`error_class`、`split`、`action`。 |
| `read_errors_omitted` | 超出明细上限（4096 条）而未保留的记录数；`unreadable_ranges` 永不截断。 |
| `unreadable_ranges` | 最终不可读范围：`offset`、`length`、`win32_code`、`retry_count`、`split_depth`、`fill_byte`；相邻且错误码相同的范围会合并。 |
| `report` | `status=not_requested`、`written`（附 `path`）或 `failed`（附 `path`、`error`）。 |

`state` 取值：`pending`、`opening`、`reading`、`finalizing`、`cancelling`、`completed`、`completed_with_zero_fill`、`failed`、`cancelled`。

`error_class` 取值：`media_fault`、`transient_io`、`disconnected`、`access_denied`、`timeout`、`driver`、`partial_read`、`other`。

`action` 取值：`retry`、`split`、`zero_fill`、`abort`，表示该次失败后恢复链做了什么。

`split` 取值：`null` 或 `{ "depth", "region_start", "region_len" }`；`depth=0` 表示原块重试，`>0` 表示拆分深度。

失败/取消时 `hashes` 为空，`failure` 给出 `kind`、`message`、`win32_code`（如有）。失败/取消的报告同样不展示摘要。

### 读取恢复与零填充

恢复链保持 v1.1.1 的顺序：读取失败 → 有限重试（每个范围 1 次初始读取 + 2 次重试）→ 按逻辑扇区对齐拆分 → 范围不大于 `min_read_unit` 时停止拆分。

- **零填充容错模式（默认）**：仅当错误码属于介质读取错误白名单（Win32 `23`/`27`/`30`）时，记录不可读范围并向所有哈希器输入等长 `0x00`，然后继续处理后续范围。任务状态为 `completed_with_zero_fill`，退出码 7。
- **严格模式**：恢复链用尽后任务失败，不生成完整摘要，与 v1.1.1 行为一致。

以下情况**永远不会**被零填充：设备断开、句柄被拒绝、未知错误码、提前 EOF、用户取消。它们直接终止任务。

零填充只发生在内存中，程序不会对源磁盘执行任何写入。零填充后的摘要对应「设备可读字节 + 不可读范围的 `0x00`」这一合成数据流；被替代范围的原始内容无法确认，摘要可能与完好介质上的哈希相同，也可能不同。

### 输出位置安全

报告与重定向输出都会写入文件，因此它们的落点必须与被测盘分开，否则会改变被测盘内容。

- **开始读取之前**先解析输出位置所在卷的底层物理磁盘集合。不比较盘符：目录挂载点与跨盘卷可能让多个物理盘共用一个路径。报告位置、stdout 重定向、stderr 重定向三者都会检查。
- 确认与被测盘同盘时**拒绝执行计算**（退出码 9），不打开设备、不读取任何字节。`--allow-same-disk-report` 可强制继续，但会在 stderr 给出明确警告。
- 无法验证所在物理盘（例如网络路径）时，在 stderr 明确说明后继续执行。
- 报告目标已存在时**拒绝执行计算**（退出码 10），要求手动删除或改用其他路径。`--overwrite-report` 可显式覆盖并给出警告。
- 报告临时文件采用排他创建，失败清理只删除本次创建的文件。
- 外壳的重定向会在程序启动前就创建文件，因此重定向到被测盘的情况只能检测并拒绝，不能预防。

### 退出码

| 码 | 含义 |
| --- | --- |
| 0 | 完整成功（哈希完成且报告未失败） |
| 1 | 通用错误（内部错误等） |
| 2 | 参数错误（含非交互环境缺少 `--yes`） |
| 3 | 设备枚举/打开/容量/权限失败，或身份 Mismatch/Indeterminate，或分区布局变化/无法复核 |
| 4 | 读取失败、提前 EOF、设备断开 |
| 5 | 用户取消（含 Ctrl+C） |
| 6 | 哈希成功但报告生成失败 |
| 7 | 完成但含零填充（目标范围已全部处理，至少一个范围被填充）；零填充模式下出现坏块时的正常退出码 |
| 8 | stdout 写入失败或无进展，stdout 上的摘要可能不完整 |
| 9 | 拒绝执行：报告位置或 stdout/stderr 重定向目标位于被测物理盘 |
| 10 | 拒绝执行：报告目标已存在且未显式允许覆盖 |

报告失败不会把哈希结果改成失败：`state` 仍为 `completed`，`report.status=failed`，退出码为 6。零填充完成即使报告同时失败也保持退出码 7，避免脚本把合成摘要误判为干净结果。

### 取消与重试

- Windows 控制台安装 Ctrl+C 处理器；接收请求后不再开始新读取/新重试，等待当前不可立即中断的 `ReadFile` 安全返回，不把后续数据输入哈希器，不 finalize，释放句柄后以退出码 5 结束。
- 可恢复读取错误最多重试 2 次；仍失败时在逻辑扇区边界内拆分，直到范围不大于 `--min-read-unit`（坏块定位粒度）。默认 8 MiB 读取块 + 32 KiB 最小粒度时，拆分深度为 8，与 v1.1.1 实际行为一致。
- 短读按实际字节继续；返回 0 且未达目标长度是提前 EOF，不能当成功。

### 自动化示例

```bat
diskhash.exe hash --disk 2 --algorithms sha256,sha512,sm3 --report D:\Reports\disk2.html --yes --quiet
if errorlevel 1 echo DiskHash failed with %ERRORLEVEL%

diskhash.exe hash --disk "\\.\PhysicalDrive2" --algorithms sha256 --json --yes > disk2.json

rem 仅在非交互自动化且已由外部流程确认目标设备时使用
diskhash.exe hash --disk 2 --algorithms sha256 --no-report --yes --allow-indeterminate --quiet
```

`--yes` 只跳过开始前确认，不会跳过设备打开失败检查、身份复核、完整长度校验或读取错误检查。`--allow-indeterminate` 只允许在身份无法可靠确认时继续，不能把 `Mismatch` 变成可执行。
