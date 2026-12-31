# S6-50 验收记录 · 连通真实 Linux 主机

> 验收日期：2026-10-12
> 对应步骤：STEPS.md 的 S6-50
> 关联风险：PLAN.md 的 R15（本记录闭合该风险）

## 目标环境

| 项 | 值 |
| --- | --- |
| 地址 | `192.0.2.21:22` |
| 登录用户 | `root` |
| 发行版 / 内核 | `Linux 5.14.0-687.39.1.el9_8.x86_64`（CentOS Stream 9 / RHEL 9 系） |
| SSH 服务端 | `OpenSSH_9.9`（banner 实测） |
| 服务端声明的认证方式 | `publickey, gssapi-keyex, gssapi-with-mic, password` |
| 凭据来源 | 环境变量传入，**未写入任何文件或提交** |

## 验证方式

**不使用系统 `ssh` 客户端。** 走的是 Daisy 自己的实现：

```text
daisy-net::DirectDialer  →  russh 建连与认证  →  daisy-ssh::RemoteShell
                                                  →  daisy-term 网格
```

验收程序：`crates/daisy-ssh/examples/acceptance.rs`（7 项检查，任一失败则退出码非 0）。

```bash
DAISY_SSH_HOST=... DAISY_SSH_USER=... DAISY_SSH_PASSWORD='...' \
  cargo run -q -p daisy-ssh --example acceptance
```

## 结果：两种认证方式各 7/7 通过

### 密码认证

```text
[1/7] 主机密钥
      算法   : ssh-ed25519
      指纹   : SHA256:1Lpp1rveHriQqghpvQTZZ9/GAMOQ980ktmYTmxSkV28
      结论   : Unknown（库里没有记录，符合首次连接预期）
[2/7] 认证
      password → Success
[3/7] 远端 shell 已就绪
[4/7] 双向字节流      OK（DAISY-ROUNDTRIP-OK 回到本地网格）
      远端内核      : Linux 5.14.0-687.39.1.el9_8.x86_64 x86_64
[5/7] 远端初始尺寸    OK（stty size 报 30 100）
[6/7] resize 传到远端  OK（100x30 → 120x40）
[7/7] 远端退出码      OK（exit 7 被正确上报）

全部 7 项通过
```

### RSA 私钥认证

一次性生成 3072 位 RSA 密钥（`SHA256:rL+9eeR0KAmz3NDcJTO9SPEOhmeVAWr902bd9Zk6QAA`），
临时装入远端 `authorized_keys` 后验证，**验完即删除**（见文末清理说明）。

```text
[2/7] 认证
      publickey → Success
…（3~7 项同上，全部 OK）

全部 7 项通过
```

RSA 路径的日志确认协商到了现代算法：

```text
INFO daisy_ssh::session: 公钥认证：OpenSSH 格式的 ssh-rsa（无口令，指纹 SHA256:rL+9eeR0…）
INFO daisy_ssh::session: RSA 签名算法：rsa-sha2-512
```

这验证了步骤 44 —— `best_supported_rsa_hash()` + `RsaSigningPolicy::resolve()`
在真实的 OpenSSH 9.9 上确实选出了 `rsa-sha2-512`，而不是降级到 SHA-1。

## 主机密钥交叉核对

用系统 `ssh-keyscan` 独立取一次服务端公钥，与 Daisy 观测到的指纹比对：

| 来源 | 算法 | 指纹 |
| --- | --- | --- |
| `ssh-keyscan` | ED25519 | `SHA256:1Lpp1rveHriQqghpvQTZZ9/GAMOQ980ktmYTmxSkV28` |
| `ssh-keyscan` | RSA | `SHA256:4wHx8tzLb4wp5sENnNs8hRK6n7vLI0chfolBL0bUkh0` |
| **Daisy 观测** | `ssh-ed25519` | `SHA256:1Lpp1rveHriQqghpvQTZZ9/GAMOQ980ktmYTmxSkV28` |

**一致。** 说明主机密钥的获取与指纹计算与 OpenSSH 口径相同——
这是「指纹锁」功能可信的前提。

## 错误分类（步骤 46）在真实服务器上的表现

三类失败各触发一次，文案都是可操作的：

| 场景 | Daisy 报出的错误 |
| --- | --- |
| 错误密码 | `用户 root 在 192.0.2.21 上密码认证被拒绝，请检查密码是否正确` |
| 未授权的公钥 | `用户 root 在 192.0.2.21 上公钥认证被拒绝。请确认该公钥已加入服务端的 ~/.ssh/authorized_keys，且权限正确（600）` |

## 认证失败回退（步骤 45）真实版

配置「公钥 + 密码」两种方式，故意用一把**未授权**的密钥：

```text
[2/7] 认证
      publickey → Rejected
      password → Success
```

**先用公钥、被拒后自动改走密码并成功**，且两次尝试都被记录、可展示给用户。

## 验收中发现的真实 bug（已修复）

**这是本轮最有价值的产出。**

首轮真实主机验收时，第 7 项返回 `-1` 而不是 `7`。开日志后拿到确凿证据：

```text
russh: channel_eof                        ← EOF 先到
daisy_ssh: 远端发送 EOF                    ← 我们的 pump 在这里 break 了
daisy_ssh: 通道后台任务结束
russh: channel_request "exit-status"      ← 0.6 ms 后到，已经没人接了
russh: channel_close
```

**真实 sshd 的顺序是 `EOF → exit-status → CLOSE`，也就是退出状态在 EOF 之后。**
而 `EOF` 的语义只是「对端不会再发数据」，通道本身仍然开着。

原实现把 EOF 当成结束信号，于是把紧随其后的退出码整个丢掉。

修复：
1. `channel.rs` 的搬运任务不再因 EOF 退出，只在 **CLOSE** 或消息流结束（`None`）时收尾
2. 写入失败也不再立即退出——否则对端刚 EOF 时我们可能先写一次而错过退出状态
3. **测试服务端改成照抄真实 sshd 的顺序**（`data → eof → exit-status → close`）

第 3 点尤其关键：本地测试服务端原本把 `exit-status` 放在 `EOF` **前面**，
于是 59 个用例全绿、真机上却挂。**顺序写错就等于测了个假东西。**

## 清理说明（重要）

- 远端 `/root/.ssh/authorized_keys` **原本不存在**；验收时创建，**验收后已删除**。
  复查 `/root/.ssh/` 只剩原有文件（`id_rsa`、`id_rsa.pub`、`known_hosts`、
  `known_hosts.old`，日期均为 2024/2025），目录权限 `700` 未变
- 本地一次性 RSA 密钥 `/tmp/daisy-acceptance-key{,.pub}` 已删除
- 清理后复测：私钥认证确实不再可用（`publickey → Rejected`），密码认证正常

## 仍未验证的部分

| # | 项 | 说明 |
| --- | --- | --- |
| 1 | **SSH over IPv6 连真实主机** | 该主机没有可达的 IPv6 地址。IPv6 已在 `[::1]` 上端到端验证过（`e2e.rs`），但没连过真实的 IPv6 主机 |
| 2 | 受限登录方式 | 只用了 `root` 直登。`ForceCommand`、`Match` 规则、受限 shell（`rbash`）、跳板机等场景未覆盖 |
| 3 | 带口令私钥 | 走的是无口令密钥。带口令路径有单测覆盖（含真实的 `ssh-keygen -N` 加密夹具），但没在真实主机上跑过 |
| 4 | 老服务器 / SHA-1 | 本机是 OpenSSH 9.9，协商到的是 `rsa-sha2-512`。「兼容旧服务器」开关仍只有测试服务端的覆盖 |

第 2 项建议在你确认后续要支持的场景后补验；第 4 项需要一台老服务器（或显式把
服务端 `HostKeyAlgorithms` / `PubkeyAcceptedAlgorithms` 收窄到 `ssh-rsa`）才能做。

## 终端刷新延迟：根因与修复（2026-11-05）

**结论：不是「刷新率设得低」，而是「有数据时没人叫醒界面」。**
旧实现在空闲时唯一的重绘来源是光标闪烁（`request_repaint_after(500ms)`），
所以远端输出平均滞后 250ms、最坏 500ms——手感就是「慢半拍」。

### 数据流里的缺口

```text
远端输出 ─▶ SSH 搬运任务(russh) ─▶ mpsc 队列 ─▶ TerminalView::ui → session.pump() ─▶ 网格 ─▶ 绘制
                                              ▲
                                      队列里有货，但没人通知
```

`TerminalView::ui` 每帧只做「拉一次」；而 egui 是事件驱动的：没有输入事件、
没有动画请求就不画。整条链路上**没有一处**在数据到达时申请重绘。

| 时刻 | 旧行为 | 修复后 |
| --- | --- | --- |
| 输出到达 | 进队列，无人知晓 | 进队列 + 唤醒一次 |
| 上屏 | 等下一次光标闪烁（0~500ms，均值 250ms） | 下一帧（60Hz 下 ≤16.7ms） |
| 完全空闲 | 2 fps（光标闪烁） | 仍是 2 fps，不额外耗电 |

### 修复

1. `daisy-term::link` 增加 `Waker = Arc<dyn Fn() + Send + Sync>` 与
   `SessionLink::set_waker`（**默认空实现**，测试替身与批处理路径不受影响）；
   新增 `WakerSlot` 收口锁纪律——锁只用于克隆 `Arc`，**绝不套着锁跑回调**。
2. `PtySession` 读取线程、`RemoteShell` 的 SSH 搬运任务每送出一批数据就 `wake()`；
   收尾（子进程退出 / 通道关闭）也补一次，否则「已退出」「断连」同样要等下一个周期。
3. `daisy-app::terminal` 把 `wake()` 接到 `egui::Context::request_repaint`，
   并用 `WakeGate` 压到**一帧最多一次**：`yes`、`cat` 大文件一秒上千块，
   不去重等于让后台线程把事件循环吵上千次。
4. 非活动标签页不会被 `ui()`，其 `WakeGate` 停在「已放行」——只醒一次就不再申请，
   后台刷屏不会拖着整个界面空转。

### 回归测试

| 测试 | 位置 | 挡的是什么 |
| --- | --- | --- |
| `reader_thread_wakes_the_caller` | `daisy-term/src/pty.rs` | PTY 读取线程送完数据必须叫醒调用方 |
| `remote_output_wakes_the_interface` | `daisy-ssh/src/e2e.rs` | 远端有输出时叫醒界面（全程不拉数据，只靠通知） |
| `wake_gate_passes_once_per_frame` | `daisy-app/src/terminal.rs` | 同帧多次唤醒被合并，跨帧重新放行 |
| `local_shell_output_requests_a_repaint` | 同上 | 端到端：PTY 输出 → `egui::Context` 真的收到重绘请求 |

第 4 条做过反向验证：把 `set_waker` 摘掉后该测试 5 秒超时失败，说明测的是真路径。

### 后续：一次唤醒不要多跑一趟整窗重绘（2026-12-31）

用户反馈：macOS 经 RDP 连 Windows，Windows 上的 Daisy 再 SSH 连 Linux，Linux shell
打字延迟高，同机其他文字软件正常。

排查发现终端链路唤醒用了零延迟的 `ctx.request_repaint()`：egui 会把
`outstanding` 置 1，下一趟 pass 开头再补发一次回调，一次按键回声要多跑一整趟
全窗口重绘。RDP 会话侧此前已因同样原因改成 `request_repaint_after(1ms)`
（见 `rdp_session::UiWake::wake`），终端侧遗漏了。Windows 虚拟机 / RDP 会话里
若落到软件光栅化，整窗重绘由 CPU 完成，多出来的帧会直接叠成打字延迟。

- 终端唤醒改为 `request_repaint_after(1ms)`（`terminal.rs::request_wake`），
  一次唤醒只申请一趟重绘；新测试 `wake_requests_a_single_repaint_pass`
  钉住「下一趟 pass 开头不得再补发回调」。
- 增加诊断开关 `DAISY_LATENCY_LOG=1`：日志 `[延迟]` 行分别给出
  `按键→回声到达`（SSH 往返 + 远端 shell）与 `回声到达→本帧抽取`（界面刷新等待），
  用来区分延迟落在 SSH 链路还是显示链路。

真机日志（本地终端、Windows 端）：`按键→回声到达` 恒为 0–1ms，
`回声到达→本帧抽取` 稳定 44–54ms——SSH/PTY 链路没问题，卡在「下一次重绘要等
上帧呈现完」：vsync 把每次 present 拖到垂直回扫，wgpu 默认还允许两帧排队，
RDP 虚拟显示器刷新率又可能偏低，一次按键回声就要多等 2–3 个回扫周期。

- `main.rs::apply_present_options`：glow 关 vsync，wgpu 用
  `PresentMode::AutoNoVsync` 并把 `desired_maximum_frame_latency` 压到 1；
  默认开启，`DAISY_VSYNC=1` 可恢复垂直同步。启动日志会打一行
  `[渲染] 画面呈现：低延迟（关闭垂直同步），排队帧数上限 1`。
- 回归测试 `present_options_disable_vsync_and_cap_frame_latency`。

## 会话结束提示（2026-11-05）

用户反馈：**SSH 断开后 shell 上什么都没有**，只看到一片静止的屏幕——
分不清是「命令还在跑」还是「连接没了」。

以前只在右下角画一行 `已退出（-1）`，而且那一行还得靠界面自己醒过来才画得出；
现在改成写进终端画面本身：

```text
$ ls
…（最后一屏内容）
                              ← 空一行
连接已断开
```

- **空行按光标位置补**：光标停在新行行首时补一个 `\r\n`，否则补两个。
  写死两个会在「shell 自己收过尾」时多出一整行空白（bash 与 zsh 收尾不一致）。
  紧贴最后一行写也不行：看起来像 shell 自己输出的内容，用户会以为还能继续敲命令。
- 走网格（`TerminalSession::inject`）而不是画在面板上：提示会跟着内容一起滚动，
  也不必去算「最后一行在哪、屏幕满了怎么挤」。
- 文案按来源分开：远端只说「连接已断开」（`-1` 是 SSH 通道语义，对用户没意义），
  本地 shell 说「进程已退出（N）」——那是用户自己 `exit 3` 的结果。
- 只写一次：`is_exited()` 会一直为真，不记标志就每帧写一遍。
- 结束后不画光标：一块留在屏幕上的方块光标等于在催用户输入，而这条链路已经没人收了。

截图核对（`DAISY_SMOKE_TERM_INPUT='exit 3\n'` 注入，见 S8 文档的钩子表）：

```text
exit 3
(base) user@… ~ % exit 3

进程已退出（3）
```

回归：`ended_notice_differs_for_local_and_remote`、
`ended_notice_leaves_a_blank_line_above_it`、
`exit_writes_the_notice_into_the_screen`（端到端，真起一个本地 shell 敲 `exit 3`）。

## `ls` 的列对不齐（2026-11-05）

用户反馈：macOS 本地终端里 `ls` 出来的文件名一列一列对不齐。

**根因是制表符，不是字体也不是列宽。** macOS 的 `ls` 排版多列时用的是 `\t`：

```text
$ script -q /dev/null /bin/ls /usr/local/bin | tr '\t' '·'
docker····orbctl····prlctl
docker-compose····prl_convert····prlexec
```

alacritty 的网格把 `\t` 原样存进它落点那**一格**（视觉上应该是空白，光标随即跳到
下一个 8 的倍数），而我们的渲染层把这个 `\t` 当成文本的一部分拼进整段 galley ——
egui 对 `\t` 的步进远小于一格。于是**同一行里制表符个数不同，左移的距离就不同**，
列自然就散了。

修法只在快照出口一处：`cell_snapshot` 把控制字符统一换成空格
（`printable()`）。网格几何不动，渲染、复制、测试文本一起变正确。

回归测试 `tabs_align_columns_like_a_real_terminal` 用的就是 `/bin/ls` 真发出来的
字节：两行分别用 4 个和 1 个制表符把第二列推到第 32 列，断言第 32 列就是名字起点，
且整屏不出现控制字符。

截图核对（`ls /usr/local/bin`，三列）：三列起点稳定在 308.5 / 579.0 / 848.5 逻辑点，
行间误差 ≤0.5 点。

## 焦点：连上就该能打字（2026-11-05）

用户反馈：本地终端和 SSH 连上之后，**必须先点一下画面才能输入**。

根因很直白：`TerminalView::ui` 只在 `response.clicked()` 时 `request_focus()`，
而 egui 只把键盘事件交给**持有焦点**的控件。于是：

| 场景 | 修复前 | 修复后 |
| --- | --- | --- |
| 启动应用，本地终端已在 | 要先用鼠标点一下画面 | 直接打字 |
| 点「+ 新建终端」 | 同上 | 直接打字 |
| SSH 连上（可能等了几秒，中途点过别处） | 再点一下画面 | 直接打字 |
| 从一个标签切到另一个 | 焦点被标签栏截走，要再点画面 | 切过去就能打字 |

### 三处改动

1. **`pending_focus` 标志**：视图建好时置位，`ui()` 里消费一次。
   **不能每帧无条件抢**——那样用户点侧边栏搜索框时焦点会被拽回终端，输入框刚点上就失焦。
2. **每个终端独占控件 id**（`next_view_id` + `ui.push_id`）：原来 `allocate_exact_size`
   的自动 id 按「同一父区域里第几个控件」生成，所有终端标签页拿到的是**同一个 id**，
   焦点状态会在标签之间互相冒充，关掉标签后归属也无从判断。
3. **`select` / `close` / `move_tab` 之后补一次 `focus_active()`**：点标签栏、拖标签
   在 egui 里都算「点了别处」，焦点会被交还，不补这一下切过去还得再点。

### 顺手修掉的一个索引 bug

`close()` 原来只在 `active` 越界时才修正，关掉**前面**的标签时 `active` 不变而会话整体左移，
选中项就跳到别的会话上了。现在按「关掉的位置在 active 之前 → active 减一」走。
回归测试 `closing_an_earlier_tab_keeps_the_same_session_selected`。

### 回归测试

| 测试 | 挡的是什么 |
| --- | --- |
| `new_terminal_takes_the_keyboard_without_a_click` | 新建即拿焦点；且**只拿一次**（之后用户点输入框不能被拽回来） |
| `typing_works_right_after_the_tab_opens` | 端到端：注入 `Event::Text`，PTY 回显出文字——焦点没拿到就一个字都出不来 |
| `switching_tabs_takes_the_keyboard_back` | 切标签后焦点回到终端，不停在标签栏上 |

前两条做过反向验证：摘掉 `pending_focus` 的消费后双双失败。

### 为什么 RDP 画面没一起改

RDP 的按键转发不做「带 command 修饰」的过滤——自动聚焦意味着用户切到画面后
按 `Cmd+W`、`Cmd+Q` 这类应用快捷键会被当成远端按键发过去。先保留「点一下才接管」，
等按键过滤策略定了再说。
