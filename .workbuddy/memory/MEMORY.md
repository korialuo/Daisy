# Daisy 项目长期约定

## 交付前必须重新打包 dist/Daisy.app

用户 2026-10-14 明确要求：**每次代码改动后都要同步更新 `dist/Daisy.app`**，
不能只交代码让他自己构建——他习惯双击 `dist/Daisy.app` 直接验证。

固定命令：

```sh
cd /Users/korialuo/Workspace/daisy
DAISY_PACKAGE_PROFILE=debug scripts/build-macos.sh
```

产出 `dist/Daisy.app` 与 `dist/Daisy-0.1.0-debug.dmg`。

### 为什么要带 `DAISY_PACKAGE_PROFILE=debug`

沙箱环境跑不了 release 构建的链接步骤（依赖 Homebrew 装的 native 库），
不带这个变量会在打包阶段失败。debug 包够验证用。

### 收尾自检

打包后确认 `dist/Daisy.app/Contents/MacOS/daisy-app` 的 mtime **晚于**
最后一次提交的 mtime——否则说明包是旧的，用户会看到"跑的是旧包"那类问题
（本项目已经踩过一次：用户双击后报"RDP 会话正在收尾"，根因就是dist 里躺着
旧二进制）。

```sh
git log -1 --format="%cd" --date=format:"%H:%M:%S"
stat -f "%Sm" -t "%H:%M:%S" dist/Daisy.app/Contents/MacOS/daisy-app
```

### 顺序

提交 → 打包 → `present_files` 给出 dmg。三个动作缺一不可：
只提交不打包，用户验证不到；只打包不提交，改动没有留痕。

## 能力集（cliprdr CAPS）：只宣告真实现了的位

**回声服务端的能力集是我踩过最贵的一个坑（26 轮）。** 我们原来把服务端报的
`generalFlags`（`0x3E`）原样回去，等于宣告「锁 / 文件流 / 巨型文件我都支持」。
服务端据此**放弃 `CB_FORMAT_DATA_REQUEST`**，改用 `CB_LOCK_CLIPDATA` 跟我们
交互——Windows 剪贴板永远是空的，右键粘贴灰、Ctrl+V 粘空白。

现在固定为最小集：`version = 2`、`generalFlags = CB_USE_LONG_FORMAT_NAMES`（0x02），
与 FreeRDP 官方 `client/mac/Clipboard.m` 一致。

相关两条硬事实（真机 192.168.10.20 验证）：

1. **`CB_LOCK_CLIPDATA` 不是取数请求**（规范 §1.3.2.2.2：只要求保留文件流数据）。
   收到锁**只记日志，绝不回 `FormatDataResponse`、也不回解锁**。
   回了数据之后，服务端会**永久停止广播剪贴板变化**——正向走不通，
   反向也一起哑掉（10-15 那版忽略锁，当天广播 29 次；10-16 改成回数据后零次）。
2. **正向的成功判据是「收到 `CB_FORMAT_DATA_REQUEST`」**，不是「服务端广播回来」。
   服务端把我们的格式装进自己的剪贴板后**不会回播给发起方**（它就是变化源），
   等广播永远是空等。

标准格式（`formatId <= CF_MAX`）的 `formatName` 传 **NULL**（规范 §2.2.3.1.2.1：
无名字的格式只发一个 Unicode NUL）。第十七轮「必须带 CF_UNICODETEXT」是
没有报文证据的推断，带了十来轮毫无变化。

## 修改协议参数前先想副作用

改 RDP 能力集 / 缓存容量这类**协议参数**，不能只看"当前想达到什么效果"，
还要问"服务端会因此改走哪条路径"。真实踩坑：把 `PointerCacheSize` 报 0
想让服务端每次发全图，结果服务端把光标从 32bpp 彩色降级成 1bpp 单色，
光标直接变黑。详见 `docs/CURSOR-EVIDENCE.md`。
### RDP 剪贴板：CliprdrClientContext 的命名会骗人
`Server*` 才是**接收**回调，`Client*` 全是 FreeRDP 的**发送**函数
（`cliprdr_main.c:1178-1187` 统一挂好）。覆盖任何 `Client*` = 把发包能力清零，
症状是「协议日志看着正常但一条包都没发出去」——本项目为此踩了两次
（`ClientFormatDataRequest`、第七次排查里的 `ClientFormatListResponse`）。
反过来，**少注册一个接收回调是静默的**：`IFCALLRET(nullptr)` 直接丢弃，
FreeRDP 不报错也不打日志，症状与「参数填错」完全一样，无法从日志区分。
排查任何协议问题，**先列全接收回调清单逐个对照消息类型**，
别靠日志里「没看到某消息」反推——没注册回调时那条消息根本不会进日志。
权威依据在 `vendor/freerdp/channels/cliprdr/client/`（就在仓库里，是全量源码）。

### 排查协议 bug：自己造的常量必须能被证伪
本项目二十一轮排查里，真正的根因是「接错了协议步骤」，
而三轮的修复都建立在**规范与源码里都不存在的常量**上
（`CB_LOCK_CLIPDATA_SUCCEEDED`、捏造的 120ms 时序要求）。
硬信号：**若某个判定标志在真实日志里恒为同一个值，
说明这个判定本身可能没意义** —— 别继续去调它的另一侧。
推论：协议类问题猜到第 N 轮还没定位，就该去查规范原文，
而不是继续观察自己的观测指标。

### 界面样式一律走 design.rs
`crates/daisy-app/src/design.rs` 是唯一的设计来源：色板（三档背景 / 四档文字 /
语义色）、圆角 4·6·8、间距 4·8·12、字号 11·13·15，外加一组自绘控件
（`filled_button` / `ghost_button` / `danger_button` / `block_button` /
`segmented` / `chip` / `search_field`）。
**视图层不写颜色和像素数字**，否则改一次配色要翻遍所有文件。

四条硬约束（每条都有单测）：
1. `noninteractive.bg_stroke` 不能设 `NONE`——`ui.separator()` 靠它画线，
   设没了所有分隔线一起消失且不报错。
2. 原生控件的 `weak_bg_fill` 与 `button_frame` 必须保留——`ComboBox`、
   `ui.button` 全靠它们才有可见边界。主次之分交给自绘按钮。
   （egui 的菜单会自己把 `weak_bg_fill` 置透明，见 `containers/menu.rs:27`，
   所以放开全局底色不会把菜单项刷成色块。）
3. 中文字体在**正文族要 `insert(0)`**（拉丁也用它，否则中英混排两种字重）；
   **等宽族必须 `push` 到末尾**（Hiragino 不是等宽，放首位终端列宽全乱）。
4. `ScrollArea` 只占内容高度，排在它后面的底部操作条要补
   `available_height - footer` 的空白推到底，否则看起来像列表的最后一项。

### 为什么不用 Slint 之类换框架
`slint::platform::WindowEvent::KeyPressed` 只有 `text: SharedString`，
没有 scancode / 物理键位。RDP 必须区分左右 Ctrl（0x1D/0xE01D）、
主回车与小键盘回车（0x1C/0xE01C）、按物理位置发键。**输入模型是字符级的
GUI 框架做不了远程桌面客户端**——除非自己写 platform 后端。
「界面不好看」是缺设计系统，不是缺框架。

### 判断「跑的是哪个二进制」不要靠 grep 中文常量
`strings` 不处理 UTF-8；`grep -a "中文"` 在二进制上也不可靠。
可靠办法按序：① 直接跑它看首行打印的可执行文件绝对路径；
② 比 mtime 与 `git log` 提交时间；③ `git log -S"文案"` 定位引入提交。

### 保存主机 = 凭据整列覆盖
`daisy_store::hosts::update` 会把 `password_enc` / `key_passphrase_enc` 整列覆盖。
任何「只改非凭据字段」的保存（移动到分组、改端口、改备注）都必须先用
`main.rs::existing_secrets(store, id, &auth)` 读回原值一起写，否则密码被静默清空。
回归测试：`main.rs::tests::moving_host_keeps_password`。

### 分组只支持两层
schema 有 `groups.parent_id` 自引用，但产品约束是**父子两层**（`daisy_store::group::ensure_can_be_parent` 挡第三层）。
展示名统一走 `views::group_display_name`（子分组写作「父 / 子」），不要在视图里各写一份。

### 视图层可测性
视图只做「画 + 收集动作」（返回 `XxxAction` 给应用层），树构建/过滤/排序抽成纯函数放同文件
`#[cfg(test)] mod tests`。已有先例：`host_list::build_tree`（9 个用例）、`placement::MonitorRect`（7 个用例）。

### egui 布局的两个尺寸陷阱
1. **Window 与 ScrollArea 的尺寸循环**：`default_size` / `min_size` 都拦不住 egui 把窗口
   收缩到内容高度，而内容里的 `ScrollArea` 又按"窗口给的高度"取上限——互相牵制会把内容
   裁在窗口底边。**正解是 `fixed_size`**（对话框内容固定，禁 resize 无妨），或干脆不放 ScrollArea。
2. **ScrollArea 吃光可用高度**：排在它后面的元素（底部按钮等）会被顶出可视区。
   先算 footer 高度，给 `.max_height(available - footer)` 预留。
   （实测踩点：侧边栏「编辑 / 删除」整行消失，用户点不到。）

egui 0.36 的 API 改名：`ctx.style()` → `all_styles_mut` / `style_of(theme)`；
`ctx.screen_rect()` → `content_rect()`；`ui.close_menu()` → `ui.close()`；
`Context::set_visuals` 仍在。间距/字号要用 `all_styles_mut` 改，只改 visuals 的
`set_visuals` 不会动布局。

### 无人值守 UI 验证
AppleScript 点击被系统权限拦（-10004），无法脚本化点击界面。**合成 HID 事件也不行**：
`CGEventPost` 需辅助功能权限，实测把光标移到 (200,300) 后读回位置没动 —— 同类拦截。
可用钩子：
- `DAISY_DATA_DIR=<隔离目录>` 灌数据（`examples/seed_host.rs` / `seed_group_demo.rs`）
- `DAISY_SMOKE_MS=<毫秒>` 固定窗口到 (80,80)，再按窗口 ID `screencapture -l` 截图
- `DAISY_SMOKE_AUTOCONNECT=<主机名>` 自动连接
- `DAISY_SMOKE_OPEN=settings|new-host|new-proxy|edit-host:<名称>` 启动即打开某窗口
- `DAISY_SMOKE_RDP_KEY=win+r` 会话出图后从**应用自身的输入通道**注入按键
  （首帧后等 3 秒才发，见下条）
窗口 ID 查询脚本：`/tmp/daisy_shot.py`（ctypes 调 CoreGraphics，取面积最大的 daisy 窗口）。

### RDP 输入注入的三条硬约束
1. **键盘走 `freerdp_input_send_keyboard_event_ex(down, repeat, rdp_scancode)`**，不要自己拼
   `KBD_FLAGS_*`；扫描码 = `code | KBDEXT(0x0100)`（`KBDEXT` 定义在 `winpr/input.h`，
   与键盘标志的 `KBD_FLAGS_EXTENDED` 同值）。左右 Ctrl / 主回车与小键盘回车 / 小键盘 `*`
   与 PrintScreen **键码相同、只差扩展位**。
2. **`RdpClient` 不是 `Send`**，输入只能在会话线程里发 → 与断开指令共用一条队列，
   且线程**先批量 drain 指令再 pump**（否则拖动鼠标时输入攒到下一轮，手感发涩）。
   断开排在同一队列里，保证「断开之后不再追发按键」。
3. **注入时机**：连上后立刻发键会被远端丢掉（实测 +0.15s 发 `Win+R` 毫无反应，
   那一刻远端还在切换会话/停在登录背景）。至少等桌面稳定 ~3 秒。
   `RdpClient::send_input` 返回 `Ok` 不代表远端受理了。

### RDP 光标要自己画（别指望 FreeRDP 合成进帧）
实测：指针移动后**服务端一帧新画面都不发**，画面里也没有光标——RDP 把光标当**独立下行消息**
（`Pointer Color/Large/New/Cached Update`），绘制是客户端的事。做法：`update->pointer` 的六个回调
（`freerdp/pointer.h`）→ 自己解码位图 → 按热点贴到画面上，画出后 `CursorIcon::None` 藏本机光标。
三条硬约束：
1. **AND 掩码永远是 1bpp**，XOR 按 `xorBpp` 算——两者的行对齐基准不同，混用整张图花掉。
2. **`gdi.cursor_x/y` 不是可用的服务端坐标**：实测发完 PointerMove 也不更新（一直 (0,0)）。
   用本地指针坐标（就是我们发出去的那些），既精确又零延迟。
3. 隐藏本机光标**必须等远端位图到手**，否则画面上什么指针都没有。
已知限制：`Pointer Cached Update` 只给缓存下标、无位图，FreeRDP 指针缓存无对外接口。

### egui 里接管键鼠（远程桌面类控件）
- 画布要用 `ui.allocate_exact_size(avail, Sense::click_and_drag())`（`Sense::hover` 拿不到事件），
  点击时 `response.request_focus()`。
- 必须给焦点控件上 `Memory::set_focus_lock_filter(id, EventFilter { tab, horizontal_arrows,
  vertical_arrows, escape })`，否则 Tab / 方向键 / Esc 被 egui 拿去遍历控件，远端收不到。
- 键位优先用 `Event::Key::physical_key`（按**位置**给键、忽略键盘布局，对远端才正确）；
  退回逻辑键时要处理 Shift 派生字符（`Questionmark`/`Colon`/`Pipe`/`Plus` 等）。
- **鼠标坐标反变换按 `image_rect` 与桌面尺寸求比例**，不要按缩放比——画面等比缩放后
  **居中**绘制，漏掉居中偏移会让整块坐标平移。
- **按键卡住的防护**：按下要求指针在画面内，**抬起无条件转发**（只要这一键是我们按下的），
  否则拖到画面外松手，远端永远保持按住。用 `[bool; 3]` 记「远端还按着哪些键」。
- 滚轮 `Point` 单位是连续像素位移，**要攒够一格再发**（`trunc` 向零取整保留欠账），
  四舍五入会把慢速滚动全吞掉。正负号与 Windows `WHEEL_DELTA` 一致，不需要翻转。

### 缩放/居中类 UI 的两个通则
1. **坐标反变换一律按「绘制矩形 : 目标尺寸」求比例**，不要用缩放比——画面是
   **居中**绘制的，漏掉居中偏移会让整块坐标平移（RDP 画面的 `desktop_pos`）。
2. **画得比容器大有两种含义**：故意铺满 → 居中后由面板裁掉四周（**别给滚动条**，
   否则像 bug）；显示不全 → 给滚动条。判据是「用户是否想看全」。
   尺寸基准也要分清：适应窗口类相对**可用区域（逻辑点）**；原始大小类相对
   **设备像素**（÷ `pixels_per_point`，否则 Retina 上放大两倍发糊）。
   `views/rdp_view.rs::scale_geometry` 是这三条的参考实现（8 个单测）。

### 后台常驻进程
在本项目的 Bash 工具里 `nohup ... &` / `disown` 都会被会话清理杀掉，
必须用工具的后台任务机制（`run_in_background`）才能常驻。

### shell 脚本里 `$VAR` 后紧跟中文标点要写成 `${VAR}`
`echo "构建 $VERSION）"` 会让 bash 把全角括号并进变量名（解析成 `VERSION）`），
在 `set -u` 下直接报 `unbound variable`。脚本里所有变量引用一律写 `${VAR}`。
（实测：`scripts/build-macos.sh` 首版踩到，报错信息里的乱码字符就是案发现场。）

### 视觉资产的生成方式
应用图标用代码绘制而非生成式出图：`scripts/make-icon.py`（Pillow）产出
`daisy-icon.png`（1024 主图）、`daisy-icon.rgba`（256 原始像素，`include_bytes!` 嵌入，
省一个 PNG 解码依赖）、`daisy.icns`（打包用）。图标要在 16px 下可辨，元素少而粗。

### 注入类动作不能拿「对端回应我」当前置条件
若「我等的那个事件」正是由「我要发的那个动作」触发的，
两者互为前提 → **死锁**（本项目踩过：等服务端来索要数据才注入 Ctrl+V，
而服务端只在用户粘贴时才索要，那次粘贴正是我们注入的按键）。
判据一句话：**我等的回应，会不会由我要发的动作引发？会 → 换更早的信号。**
 RDP 剪贴板的正确顺序：格式列表 → 回执(OK) → 注入 Ctrl+V
 → 服务端发 FormatDataRequest → 应答数据。
注意 `CB_RESPONSE_OK` 只表示「这批格式收到了」，**不等于**「我要来取」。

### 协议类改动必须真机跑一次，单测绿不等于对
第二十一轮 505 测试全过、clippy 零警告，照样错——
单测验证的是「代码按我理解的方式跑」，而误解的是「协议怎么走」。
**凡是有对端参与的实现，单测只能钉住内部一致性，不能替代实测。**

### 关键 ID / 组合要打进 info 日志
本项目靠 `上报格式列表 3 种：0xd / 0xd / 0x1` 一眼看出
「CF_LOCALE 被误写成重复的 CF_UNICODETEXT」。
凡是「一组值」参与正确性的地方（格式 ID 列表、能力位、按键序列），
都该在 info 级别原样印出来——比事后靠猜便宜得多。
