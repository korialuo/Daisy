# SFTP 文件管理（Linux / SSH 主机）

> 2026-11-12 实现，此后行为未变。界面截图见 [`sftp-dialog.png`](sftp-dialog.png)。

## 入口

| 位置 | 条件 |
| --- | --- |
| 侧边栏选中主机的底部**文件**按钮 | 仅 SSH 主机 |
| 主机右键菜单 →「文件…」 | 仅 SSH 主机 |

点击后弹出「文件 · <主机名>」对话框，后台另起一条 SSH 连接（不复用终端的会话，
避免和终端的通道收发任务纠缠；用完就关）。

## 界面

```
┌ 文件 · 主机名 ────────────────────────── × ┐
│ 家目录  上一级   /home/user                │
│ ┌──────────┬────────────────────────────┐ │
│ │ 目录树    │ 名称      大小   修改时间  权限 │ │
│ │  /       │ dir1       —    2026-…  drwxr-xr-x │
│ │  > etc   │ a.txt     1.2 KB 2026-…  -rw-r--r-- │
│ └──────────┴────────────────────────────┘ │
│ 已下载 a.txt（1.2 KB）到 ~/Downloads        │
└────────────────────────────────────────────┘
```

| 位置 | 右键菜单 |
| --- | --- |
| 文件 / 目录行 | 下载、复制、删除 |
| 空白处 | 粘贴（剪贴板空时**置灰**）、上传、刷新 |

- **单击目录树**即进入该目录（不是「先展开、右边不动」——那种会让人以为点空了）。
- **双击列表里的目录**进入；**双击文件**直接下载。
- 删除有二次确认；目录必须为空（SFTP 的 `RMDIR` 语义），非空时会明确说「不是空目录」。
- 下载落到 `~/Downloads`，重名自动加 ` (1)`；上传走系统文件选择器。
- 传输中底部有转圈 + 文案，成功提示停留 5 秒，失败红色常驻直到下一次操作。

## 协议层为什么自己写

`russh-sftp` 绑的是旧版 `russh`（0.5x），本项目用 0.64，两套 `Handle` 类型不兼容。
用到的只有十来个包型，而且是**串行请求**（发一个等一个），自己实现更可控：

`crates/daisy-ssh/src/sftp.rs` —— SFTP v3 子集（`draft-ietf-secsh-filexfer-02`）：

| 操作 | 包型 |
| --- | --- |
| 握手 | `INIT` / `VERSION` |
| 列目录 | `OPENDIR` / `READDIR` / `CLOSE` |
| 读属性 | `LSTAT` |
| 读 / 写 | `OPEN` / `READ` / `WRITE` / `CLOSE`（32 KB 一块） |
| 删 | `REMOVE`（文件）/ `RMDIR`（空目录） |
| 路径 | `REALPATH`（也用来拿登录用户的 home） |
| 改 | `RENAME` / `MKDIR`（客户层已具备，界面暂未开） |

几个实现要点：

- **属性解析必须精确**：`READDIR` 一次给几十组 `ATTRS`，`flags` 里没读到的字段
  一个字节都不能少读（`SIZE` / `UIDGID` / `PERMISSIONS` / `ACMODTIME` / `EXTENDED`），
  错一位后面全乱。单测 `attrs_reader_stops_exactly_after_the_attributes` 钉住这条。
- **包可能跨 SSH 数据帧**：读侧攒字节再按 4 字节长度切包。
- **校验 request-id**：串行模型下响应理论上是下一个包，但错位了要立刻发现，
  而不是把上一轮的句柄当成这一轮的。

## 线程模型

```text
  界面线程                     后台线程（current_thread runtime）
  ────────                     ──────────────────────────────
  list/download ─▶ 命令队列 ─▶ SftpClient ──▶ 远端
  try_recv     ◀─ 事件队列 ◀─ Listed / Busy / Info / Error / Closed
```

与 `RemoteShell` 同一套取舍：请求队列用 tokio 的（后台要 `.await` 收），
事件队列用标准库的（界面要 `try_recv` 不阻塞）。

## 验证

### 1. 协议链路（真实 OpenSSH 服务端）

```sh
# 容器里的真 sshd（atmoz/sftp：OpenSSH + chroot 用户）
docker run -d --rm --name daisy-sftp-test -p 2222:22 atmoz/sftp testuser:testpass:::upload
DAISY_SFTP_URL="testuser:testpass@127.0.0.1:2222" \
  cargo run -p daisy-app --example sftp_probe
```

实测输出：

```
[1] 家目录：/
[2] 共 1 项：  drwxr-xr-x  -  upload
[3] 已建测试目录 /upload/.daisy-sftp-probe
    上传 52 字节 → /upload/.daisy-sftp-probe/probe.txt
[4] 下载 52 字节，内容一致：true
[5] 远端复制 52 字节 → /upload/.daisy-sftp-probe/copy.txt
[6] 重命名 copy.txt → renamed.txt
[7] 已清理 /upload/.daisy-sftp-probe
全部通过
```

探针也支持从加密库读主机（不给 `DAISY_SFTP_URL` 时）：
`cargo run -p daisy-app --example sftp_probe -- LinuxServer1`。

### 2. 界面

| 手段 | 验证点 |
| --- | --- |
| `DAISY_SMOKE_OPEN=files:<主机名>` | 对话框能打开、树与列表正确渲染（`docs/sftp-dialog.png`） |
| `DAISY_SMOKE_SFTP_DOWNLOAD=/upload/readme.txt` | 真实下载一次，状态栏出现「已下载 readme.txt（17 B）到 ~/Downloads」 |

窗口内点击类交互（右键菜单、双击进入）无法脚本化——合成鼠标事件被辅助功能权限拦
（见 `docs/UI-POLISH.md`），靠代码路径与 `host_list` 的既有用法一致来保证。

## 已知限制

| 限制 | 原因 |
| --- | --- |
| 不支持经跳板机 / 代理的文件管理 | 走 `build_connection_plan` 的 `Jump` 分支需要先建跳板机通道再在其上开 sftp，属另一条链路；选中这类主机会提示「暂未支持」 |
| 复制只支持文件，不支持目录 | 目录要递归遍历 + 逐个复制，得先有「任务列表 / 进度」这层 |
| 粘贴只在同一台主机内 | 跨主机粘贴要两条连接同时在线，语义也要另外定义 |
| 没有传输进度百分比 | 协议层已分块，但还没把进度回调接到界面；目前只有「下载 xxx…」的忙碌态 |
| 符号链接按文件展示 | 用 `LSTAT`，大小是链接本身；点开链接指向的目录会失败 |
