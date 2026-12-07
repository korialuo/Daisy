# UI 打磨

> 起于 2026-10-13 用户反馈「界面还是不美观」，当时要求先记录后调。
> **2026-11-05 已按这份清单整体重做**，下表保留原始问题描述，末尾给出现状。

## 结论：问题不在 egui，在于从来没有设计系统

改造前的 `theme.rs` 只有两行：

```rust
Self::Light => Visuals::light(),
Self::Dark => Visuals::dark(),
```

全项目搜 `corner_radius` / `Shadow` / `Widgets` 是 **0 处**——界面就是 egui 的
出厂外观：直角、所有按钮一个样、没有层次。换 GUI 框架解决不了这个问题，
因为 egui 完全支持圆角、阴影、自定义五态与自绘控件。

现在所有设计决策集中在 `crates/daisy-app/src/design.rs`：
色板（三档背景 / 四档文字 / 语义色）、圆角（4·6·8）、间距（4·8·12）、
字号（11·13·15）、以及一组自绘控件。视图层不再出现颜色和像素数字。

## 项目约定（2026-11-05 修订）

原约定是「界面不用图形图标，视觉层次靠字号、颜色与留白实现」。
修订为区分两类：

- **内容图标**：仍然不用。主机类型、分组、状态一律靠文字与色块表达。
- **控件符号**：搜索放大镜、加号、折叠箭头、关闭 × 这类**功能性**符号可以用，
  但必须用 `Painter` 画线条，**不能当字体字形打出来**——
  Hiragino Sans GB 没有 `▸ ▾ ⚙` 这些字形，会渲染成方框（实测过）。

## 骨架约定：面板顺序决定嵌套（2026-11-05）

egui 的 `Panel` **按添加顺序切分剩余空间**，所以顺序写错不会报错，只会默默
长成另一个样子。当前顺序固定为：

```
Panel::bottom("status_bar")   ← 最先，才能横跨整个窗口宽度
Panel::left("sidebar")        ← 侧边栏占满剩余高度（顶到窗口上沿）
Panel::top("tab_bar")         ← 只占侧边栏右侧，与下方终端左对齐
CentralPanel                  ← 必须最后
```

标签栏一度排在最前，结果它横跨整窗、骑在分组树上面。用户要的是
「标签属于内容区」——**侧边栏是独立的一列，不是标签栏的背景**。

## P1 · 影响观感的硬伤

| # | 问题 | 2026-11-05 的处理 |
| --- | --- | --- |
| 1 | 标签页样式简陋，选中态看不出来 | ✅ 选中项改为「底部 2px 强调线」，不再填整块色；关闭 × 用 Painter 画，位置始终预留（否则鼠标扫过时整排标签会左右跳） |
| 2 | 主次按钮无区分 | ✅ 三档语义：`filled_button`（有底色）/ `ghost_button`（平时透明，悬停显底）/ `danger_button`（悬停泛红）。侧边栏那颗 2×2 的「新建/新建/编辑/删除」全部拆掉，只留一个占满宽度的「新建主机」 |
| 3 | 对话框仍是原生外观 | ✅ 圆角 8、柔和投影、标题栏去掉折叠三角（和关闭键长得像，容易点错）。设置窗口 600 → 660，路径不再被裁 |
| 4 | 终端区无内边距 | ✅ `TabContent::ui` 给终端套 8pt 内边距；RDP 画面仍然铺满 |

## P2 · 层次与信息密度

| # | 问题 | 处理 |
| --- | --- | --- |
| 5 | 分组树行高偏紧 | ✅ 主机行 42pt：协议徽标 + 名称 + 端点两行，端点用小一号字弱化 |
| 6 | 协议标签与地址挤在一行 | ✅ 协议做成**色块徽标**（RDP 蓝 / SSH 绿），单独占位；地址下沉到第二行 |
| 7 | 「主机 (6)」与搜索框缺层次 | ✅ 去掉「主机 (N)」标题（数字已在状态栏），搜索框加图标与圆角底，聚焦时描强调色边 |
| 8 | 状态栏信息平淡 | ✅ 左侧用状态点 + 分隔符：`● 已加密 · 主机 1 · 代理 0 · 会话 1`，右侧放设置与版本 |

## P3 · 细节

| # | 问题 | 处理 |
| --- | --- | --- |
| 9 | 圆角偏小 | ✅ 全局 4 / 6 / 8 |
| 10 | 深色下选中不显眼 | ✅ 选中行 = 底色 + **左侧 2px 强调条**；颜色差异之外再给一条明确的边 |
| 11 | 空状态只有一句提示 | ✅ 分「还没有主机」/「没有匹配的主机」两态，前者带操作指引 |
| 12 | 滚动条常驻 | ✅ `ScrollStyle::floating`，8pt 细条 |

## 顺带修掉的两个隐性故障

- **`noninteractive.bg_stroke` 设成 `NONE` 会让 `ui.separator()` 全部消失**——
  菜单分组、表单页脚的分界一起没了，且不会报错。已改为 0.5px 细线，并有单测钉住。
- **中英混排字重不一致**：中文字体原本是**末位回退**，拉丁走 egui 自带的细体、
  中文走 Hiragino，「Windows测试机」一行里两种字重，看着像排版错乱。
  改为正文族**首位**（拉丁也用它的字形）；等宽族仍保持回退，否则终端列宽会乱。

## 尚未做的

- **动效**：切换标签、列表 hover 都是瞬变，没有过渡。要不要加取决于偏好。
- **窄窗口 / 高缩放下**（0.5–3.0 倍）的排版表现，没逐档截图核对。
- **浅色主题**只核对了主界面与设置页，未穷举所有状态。
- 设计稿里的 `⌘N` 快捷键提示没有做（快捷键本身还没绑）。

## 这样验证

```bash
# 深色主界面（含选中态）
DAISY_DATA_DIR=/tmp/daisy-res DAISY_SMOKE_SELECT="Windows测试机" \
  cargo run -p daisy-app

# 设置 / 表单 / 代理表单：不用点鼠标就能摆出构图
DAISY_SMOKE_OPEN=settings|new-host|new-proxy cargo run -p daisy-app

# 自动连接某台主机（密码从库里取，不需要额外环境变量）
DAISY_SMOKE_AUTOCONNECT="Windows测试机" cargo run -p daisy-app

# 浅色主题：在 $DAISY_DATA_DIR/config.toml 里写 theme = "light"
```

`DAISY_SMOKE_SELECT` / `DAISY_SMOKE_OPEN` 这两个钩子存在的意义：选中态（强调条 + 底色 +
底部操作条）和二级窗口都只能靠点击露出来，而合成鼠标事件被辅助功能权限拦，没有钩子
就只能靠碰巧点到。

按窗口 ID 精确截图（只拍 Daisy，不把桌面其它窗口带进去）：

```bash
ID=$(swift scripts/win-id.swift Daisy | head -1)
screencapture -x -o -l$ID out.png     # -o：不要系统阴影，背景透明
```

阅读顺序：先用 `-o` 拿干净窗口图，需要投影时再用 Pillow 用 alpha 通道合成一层
高斯模糊的黑色阴影（README 里那两张就是这么来的）。

## 二级界面的表单几何（2026-11-07，11-08 修订）

两轮反馈、两次都不一样：

| 轮次 | 用户原话 | 真因 |
| --- | --- | --- |
| 11-07 | 「字体没对齐，间距不协调」 | 控件左边缘有三套、行距在 34/37.5 之间跳、说明文字与字段脱节 |
| 11-08 | 「× 按钮没有在最右边；证书指纹的文本没有对齐；所有控件应该左对齐，不要居中」 | ① egui 自带标题栏把标题居中、关闭键离右边缘 23pt ② 证书区块是裸 `ui.horizontal`，整块顶在内容最左边 ③ 标签是**右对齐**，看起来像在 80pt 的槽里居中 |

### 现在的规则（`views/mod.rs` 一处定义）

| 项 | 值 | 作用 |
| --- | --- | --- |
| 标签列 | 80 宽、**左对齐** | 与分节标题共用一条左边界；右对齐会让 2 字/3 字标签像在槽里居中 |
| 标签↔控件 | 10 | 由行内 `item_spacing.x` 直接充当，不再额外 `add_space` |
| 行高 | 28 | 文本输入、数字框、下拉框、按钮同高 |
| 行距 | 10 | 比默认 8 松一点，整片不至于糊成一堵墙 |
| 字段↔说明 | 2 | 说明贴住它解释的那个字段 |
| 分节标题 | 上方 26、下方 6 再一条分隔线 | 标题与**自己那组**更近，与上一组拉远 |
| 标题栏 | 自绘，高 32 | 标题左起、关闭键贴右边缘（离边 16，原来是 23） |

对外：`field` / `field_ui` / `hint` / `section` / `section_with_note` / `divider`、
`dialog`（外壳）、`text_row` / `number_row` / `scroll_body`（尺寸）。
**新增表单行一律走它们**，不要手写 `ui.horizontal`。

### 五个坑，全是渲染出来才发现的

1. **`allocate_ui_with_layout` 会按内容收缩**，它给的尺寸只是上限。这是
   「控件没对齐」的**真因**：`field_label` 用它「占 80 宽」，实测「名称」占 26、
   「剪贴板」占 39、空标签占 0 —— 控件左边缘在 175 / 201 / 215 之间跳，
   说明文字和「测试连接」整整左移 26pt。改成 `allocate_exact_size` + `Painter`
   画字才真正固定住这一格。
2. **行内 `item_spacing` 会再叠一次**。`add_space(10)` 的实际效果是
   80 + 10 + 8 = 98（横向布局在两个元素之间自动插一次间距），与常量对不上。
   现在直接让 `item_spacing.x = FIELD_GAP`，总量就是 80 + 10 = 90。
3. **`horizontal_centered` 不能用**。它按「可用高度」给整行居中，在 `ScrollArea`
   里可用高度是整个滚动区——第一行就把窗口吃掉，后面的行全被挤到可视区外
   （实测整张表单只剩「名称」一行）。
4. **`desired_width(available_width())` 在 `ScrollArea` 里会正反馈**。滚动区的
   内容宽度反过来由内容决定，输入框要「尽可能宽」就一路撑到整窗宽。宽度必须
   是常量（`FIELD_WIDTH`）。
5. **`DragValue` 的数字是居中的**，而且有两层原因叠在一起：它在非编辑态其实
   是个 `Button`，文字对齐取自 `ui.layout().horizontal_align()`，而
   `Layout::left_to_right(valign)` 的 `main_align` **默认是 Center**；就算设了
   `.with_main_align(Align::Min)`，`add_sized` 内部又用
   `centered_and_justified`（`main_align` 也是 Center）把它冲掉。
   解法：不走 `add_sized`，改成「建一个左对齐的子 ui + 用
   `interact_size` 指定宽度」。

### 对话框外壳（`views/dialog`）

`title_bar(false)` + 自绘标题栏，原因就是上面「× 离边 23pt」：
egui 的标题栏给关闭键套了一圈 `Heading` 字高的内边距，再叠上外框的 8pt。
外框内边距同时归零（`Frame::window(...).inner_margin(ZERO)`），标题栏与内容区
各自管自己的内边距——否则 × 永远离边 ≥ 8pt。

代价：没有标题栏时 egui 会把**整块面板**当拖动区，与表单里的 `DragValue` 拖动、
指纹文字选择打架，所以 `drag_area(WindowDrag::Off)` —— 对话框固定在中央。

### 两条与「内容放不放得下」有关的处理

- **说明文字必须 `.wrap()`**：egui 在横向布局里默认不换行（`Extend`），一行行地
  把窗口顶宽——实测把 440 宽的对话框顶到 548。换行之后窗口宽度才由代码说了算。
- **证书指纹的空态整块不画**：那句「尚未记录」是占位不是信息，却要占掉
  「标题 + 说明 + 一行正文」三行。省下来正好让「代理 / 跳板机」不用滚动就能看见；
  首次连接记下指纹后这一节自然出现。表单主体另有 `scroll_body`，显式给底部
  按钮条留 54pt，否则 `ScrollArea` 会吃满高度、把最后一行从中间切断。

### 回归测试

`views::host_form::tests::every_form_row_shares_the_same_two_columns`：真起一个
`egui::Context` 渲染整张表单，断言**所有行**的标签左边缘相同、控件左边缘相同、
两者距离正好 90。`field_ui` 里用 `thread_local` 记下每行的两个 x（只在
`cfg(all(test, unix))` 下编译）。

反向验证过：把 `field_label` 换回 `allocate_ui_with_layout`，用例立刻报
「第 3 行的控件没落在同一条竖线上（175 vs 201.75）」。

四个界面的现状见 `docs/dialogs.png`（左上设置、右上新建主机、左下新建代理、
右下编辑主机；图中的主机与地址都是虚构的演示数据）。

## 应用图标

要求：**有 daisy 元素、跟终端有联系、扁平化**。

两轮都在做同一件事，方向不同：

| 时间 | 用户反馈 | 处理 |
| --- | --- | --- |
| 2026-11-05 | 旧图标是蓝渐变底 + `>_`，只有终端没有 Daisy，渐变也不扁平 | 换成深灰蓝底 + 八瓣白花 + 琥珀方块花心，`>_` 单独摆在花下面 |
| 2026-11-07 | 「`>_` 可以放进菊花中心；花瓣小一点圆润一点；花心放大」 | 花心从边长 152 的方块换成直径 420 的圆盘，符号挖进花心；花瓣改 12 片短椭圆，根部压到花心下面 |
| 2026-11-07 | 「`>_` 符号太扁，改成 `>_<`」 | 三笔画重新配比：折线拉高到 0.33 直径、横杠 0.22，视觉宽高比从 2.2 收到 1.59 |

### 构图

```text
┌────────────────────────┐
│     ✿ 十二瓣雏菊        │  花瓣：冷白 #F0F4F9，十二个椭圆，根部压在花心下
│   ┌──────────────┐     │
│   │     >_<      │     │  花心：琥珀 #F6B844 圆盘，直径 420
│   └──────────────┘     │        `>_<` 用底色挖出来（正负形）
└────────────────────────┘  底：深灰蓝 #22252C，圆角 0.2237（macOS 标准）
```

三件事各管一层语义：

| 元素 | 说的是 |
| --- | --- |
| 十二瓣白花 | Daisy 这个名字本身 |
| 大号琥珀花心 | 终端的光标 / 高亮块；比早期版本大得多，成了画面唯一的焦点 |
| 花心里的 `>_<` | 提示符 + 表情。用底色挖出来，读作「一朵开在命令行上的花」，顺带有了点脾气 |

全扁平：纯色块、无渐变、无阴影、无高光。

### 几个调过的数值

| 项 | 值 | 为什么 |
| --- | --- | --- |
| 底色 | `#22252C` | 比应用自己的深色面板（`#1C1C1E`）亮一档。同深的话图标贴在深色 Dock 上只剩花瓣浮着，圆角轮廓消失 |
| 花瓣数 | 12 | 8 片配大花心像「太阳」（瓣短、缝大）；12 片才有一朵盛开雏菊的密度；16 片在 16px 会糊成一圈白 |
| 花瓣 | 内 178 / 外 368 / 宽 106 | 长 190、长宽比 1.79。**内半径小于花心半径（210）**，根部压在花心下面，看起来才是「从花心里长出来」的；露在外面会像一圈齿轮 |
| 花心半径 | 210 | 直径 420，占整个图案的 57%。`>_` 要有地方舒展，只能把花心放大 |
| 折线 | 宽 `0.145` / 高 `0.33`（× 花心直径） | **高度是关键**。最早的 `>_` 视觉宽高比 2.2，用户原话「太扁」。拉高到 0.33 后是 1.59；再高（0.36）横杠会被衬成一条短线，读成 `>-<` |
| 横杠 | 长 `0.22`、比折线下端低 `0.015`（× 花心直径） | 长度要大于单个折线宽，才读得出 `_`；略低于折线下端，因为 `_` 在真实文本里落在基线之下 |
| 笔宽 | `0.088 × 花心直径` | 32px 下只剩 1px 出头，再细就断 |
| 居中方式 | 按三笔画的**实际总宽**居中 | 上一版按标称 span 居中、内容只画到 0.84 span，整体左偏 8%——肉眼看就是「符号歪了」 |

### 尺寸核对

`docs/icon-showcase.png`：深底与浅底各一行 256/128/64/48/32/16，
外加 32 与 16 的 5 倍像素放大（NEAREST）。128 以上细节完整，64 还看得出
十二瓣，48 与 32 能认出「白花 + 黄心 + 深色缺口」，16 只剩花形与一颗黄心
——这是图标在这个尺寸下的常态，关键是**不糊成一团**。

### 重新生成

```sh
~/.workbuddy/binaries/python/envs/default/bin/python scripts/make-icon.py
./scripts/build-macos.sh          # 把新 icns 拷进 .app
```

脚本一次产出：`daisy-icon.png`（1024 主图）、`daisy-icon.rgba`（256 原始像素，
被 `include_bytes!` 嵌进二进制当窗口图标）、`daisy.icns`、`daisy-icon.ico`
（Windows 的 exe 资源图标，8 档尺寸），以及上面那张 `docs/icon-showcase.png`。

> macOS 会缓存 Dock 里的图标。换过 `.app` 后若还显示旧图标，`killall Dock` 一下。

---

## 文字垂直居中：从字体度量上修（2026-11-11）

用户原话：「界面所有控件上的文本，要垂直居中，不然不好看」。

### 现象与量化的偏差

不是某一处没对齐，而是**每一处都整体偏高**——所以他说「所有控件」。
拿 `design::chip` 做了个探针：13px 中文在 24pt 高的胶囊里，

| 量 | 值 |
| --- | --- |
| 控件高 | 24.0 |
| 行框高（`galley.size().y`） | 19.5 |
| 墨迹高（`galley.mesh_bounds`） | 13.0 |
| **墨迹中心 − 控件中心** | **−3.25pt** |

行框是 1.5em，墨迹只有 1.0em 且贴着行框**顶部**：epaint 的行框高是
`ascent − descent + line_gap`（`text/font.rs`），冬青黑体的 line_gap 有 0.5em，
而汉字墨迹占满 ascent 那一段、下面 0.5em 全是空的。所有「行框居中」的控件
于是都偏上 0.25em。

### 两处改动

1. **字体度量改正**（`fonts.rs`）：给界面字体挂
   `FontTweak { y_offset_factor }`，值由字体自己算出来，不写死：
   `row = ascent − descent + line_gap`、`墨迹中心 = ascent + 轮廓盒中心`、
   `factor = (row/2 − 墨迹中心) / size`。本机算得 **0.25**，与实测 3.25/13 一致。
   - 这个量按 em 取比例，11px 小字与 15px 标题自动成比例，不用逐字号调。
   - **只作用于界面**：终端是按格定位的，整体下移半个字高会顶到下一行。
     UI 与等宽族因此是两份 `FontData`，但**共用同一段字节**
     （`Box::leak` + `Cow::Borrowed`），22MB 的 ttc 不会因为要两个 tweak 就复制一遍。
2. **文本框的 `LEFT_TOP`**（`views/mod.rs::text_row`）：`TextEdit` 的默认垂直对齐是
   `LEFT_TOP`（多行语义），强制 28 高之后文字全挤在上沿，比中心高 2.5pt。
   加 `.vertical_align(Align::Center)`——这一条与字体无关，单独就会造成「输入框
   文字贴着上边框」。

顺带把主机列表的两行（名称 / 地址）从「各自 `rect.top() + 固定偏移`」改成
**按两行的实际高度整块居中**，徽标对齐名称的墨迹中心：固定偏移在字体度量
改过之后一定会偏，这属于同一类错误。

### 怎么验证的

- **单测是裁判**：`fonts::tests::y_offset_factor_centers_the_ink` 用 egui 自己排一次版，
  断言「按算出来的 factor 改正后，墨迹中心与行框中心之差 < 0.6pt」。
  公式与 epaint 的实际算法走散（换字体、升级 epaint）时这条会先红——
  我第一版就漏了 `line_gap`，正负都反了，正是它抓出来的。
- **改前改后对像素**（2x 截图，量墨迹行范围）：

| | 标签墨迹中心 | 输入框文字中心 | 差 |
| --- | --- | --- | --- |
| 改前 | 138.5 | 133.5 | −5.0px（2.5pt 偏高） |
| 改后 | 145.5 | 145.5 | **0** |

- 回归：`scripts/check.sh` 全绿（fmt / 测试 / clippy / Windows 交叉检查 / 界面冒烟）。

---

## 输入框的左右内边距（2026-11-11）

用户原话：「这里的 placeholder 要和左边稍微留一点距离，输入框的光标也是」（附「新建分组」截图）。

`TextEdit` 的默认内边距是 `Margin::symmetric(4, 2)`——4pt 在 28 高的框里几乎看不出来，
中文占满字高、左边缘对齐得很紧，占位文字和光标都像贴在边框上。
2x 截图量出来：**文字墨迹离左边框只有 2.5pt**。

改成 `left/right = 10`（与胶囊按钮、搜索框的 9–10 同档），量出来 **10.5pt**。
光标与占位文字共用这条内边距，改一处两个都跟着走。

两个附带约束：

1. **上下内边距不能跟着放宽**。`TextEdit` 的高度是
   `行框高 + 上下边距`（再 `at_least` 最小高度）——13px 中文行框 19.5，
   上下各 5 就是 29.5，会把 `ROW_HEIGHT` 的 28 顶开，同一列的高度又参差了。
   所以只改 x，y 保持 2。
2. **数字框（`DragValue`）要一起对齐**。它的非编辑态是个 `Button`，
   左内缩取 `spacing.button_padding.x`（默认 4）。只改文本框会出现
   「地址」内缩 10pt、「端口」内缩 4pt，同一列两行左边缘错开——所以在
   `number_row` 里把 `button_padding.x` 也设成同一个常量。

回归：`scripts/check.sh` 全绿（609 测试 / clippy 零警告 / Windows 交叉检查 / 界面冒烟）；
2x 截图核对「分组名称」占位、地址与端口两行左边缘、文字垂直中心（偏 0.25pt 内）。

---

## 侧边栏「新建分组」入口（2026-11-11）

用户原话：「新建分组这个 + 号的位置和本身意义不明确，换个地方，一目了然」。

原来是搜索框右侧的一枚**裸加号**（`design::plus_icon_button`，只有 tooltip）。
问题不在位置在**符号本身**：`+` 紧贴搜索框，读起来是「搜索选项 / 高级筛选」，
没有任何线索指向「分组」；而 tooltip 要悬停才出现，等于没有。

改法：

| 改前 | 改后 |
| --- | --- |
| `＋ 新建主机`（满宽主按钮） | `＋ 新建主机`（吃掉剩余宽度） + `新建分组`（描边次按钮） |
| 搜索框右侧一枚裸 `+` | 搜索框恢复整行宽度 |

- 两个入口并排、**都写全四个字**——分不清「建主机 / 建分组」的问题从此不存在。
- 次按钮用**描边 + 居中文字**，不用填充：同高的填充色块会和主按钮抢同等分量，
  侧边栏又回到「两个主操作」的老毛病。
- 宽度按文字量出来（`outline_button_width`），不是写死的数：换文案、换字体都不会把字挤掉。
- 顺手删掉 `plus_icon_button` / `icon_button` / `ICON_BUTTON`（唯一用处就是那枚加号）。

回归：`scripts/check.sh` 全绿（609 测试 / clippy 零警告 / Windows 交叉检查 / 界面冒烟）。

---

## 状态记忆：窗口尺寸 + 每台主机的远端分辨率（2026-11-11）

用户原话：「打开 app 记住上次的窗口大小，windows rdp 打开要记忆最后一次的分辨率」。

### 1. 窗口尺寸

存进 `config.toml` 的 `[window]` 段（逻辑点），而不是交给系统的「恢复上次位置」：
三平台口径一致、用户能手工改、窗口**位置**仍由系统管（多屏插拔时系统更清楚该摆哪）。

三个实现细节，缺一个就出错：

| 细节 | 为什么 |
| --- | --- |
| 尺寸稳定 **600ms** 后才落盘 | 拖边缘时 `screen_rect` 每帧都变，逐帧写等于每帧重写 config.toml |
| 等待期间 `request_repaint_after` | 桌面静止时事件循环会睡过去，睡过去就永远等不到「稳定」那一刻 |
| 恢复时 **乘以 `ui_scale`** | 配置存的是逻辑点，`ViewportBuilder` 收的是原生点；`pixels_per_point = 基准 × ui_scale`，不乘回去则开了 1.25 倍缩放的用户每启动一次窗口就小一圈 |

不记的两种情况：**冒烟测试**（把窗口钉成 1200×800 好截图，记下来就带进用户启动）与
**最大化**（记下来是个「恢复后不会最大化」的超大窗口）。

### 2. 远端分辨率

主机记录里本来就有 `hosts.resolution`（`fit-window` / `1600x900`），但工具栏改了只作用于当前会话，
**从不落库**——所以每次重开都退回默认。现在工具栏的选择经 `RdpAction::ResolutionChanged`
交给应用层写回主机记录（与缩放同一条路，同样要带原凭据），下次建连直接按它来。

判「有没有变化」用的是 `reported_resolution` 字段而不是「上一帧的值」：
`pending` 是单槽，同一帧里若已有别的动作（比如证书待入库），拿上一帧比就会把这次选择永远丢掉。

顺带修的**回归**（这次改动带出来的）：`FitWindow` 一旦成为「初始状态」，
连接时的跟随请求**必然**早于 `disp` 通道就绪而失败，而 `flush_resolution` 已经记下
`last_sent`，此后每帧的 `want` 都被当成重复请求丢掉——桌面永远停在 1280×800，
工具栏还挂着「disp 通道还没连上」。现在 `DisplayReady` 时清掉 `last_sent`，下一帧按真实可用区域重发。

### 3. 怎么验的

`DAISY_SMOKE_RESIZE=1000x700`（新增钩子）把「改窗口」这一步从应用内部做掉，
其余走真实链路：

| 步骤 | 结果 |
| --- | --- |
| 钩子改窗 → 等稳定 | `config.toml` 出现 `[window] width = 1000 height = 700` |
| 杀掉进程 → 正常重启 | CGWindow 读回 **1000×732**（含 32pt 标题栏 ⇒ 内容区 1000×700） |
| RDP 切 1600×900 | 日志：`记住这次选择：1600x900` → `已保存主机「Windows测试机」的分辨率：1600x900` |
| 再连（不设钩子） | 工具栏直接显示 **1600×900**，桌面按该尺寸建连 |
| 跟随窗口 | 日志：首请求失败 → `disp 通道就绪` → **重发成功**；画面铺满 |

单测 6 条：`resolution_settings_round_trip_through_the_toolbar`、
`display_ready_allows_follow_to_retry_after_early_failure`、
`remembered_resolution_reaches_connection_params`、`restored_window_size_scales_with_ui`，
以及 core 的 `window_size_round_trips_through_toml` / `zero_window_size_is_rejected`。

---

## 测试连接的一句话结论 + 密码点的密度（2026-11-12）

用户原话：「测试连接正常使用绿色字体显示『连接正常』，否则显示『连接异常，并给出简单错误提示』。
密码的点间距小一些。」（附「新建主机」截图，那行写着 `192.0.2.34:22 — 192.0.2.34:22 可以连接`）

### 1. 结论只写一句话

改前的文案是**地址重复两遍**加一句「可以连接」，成败全靠读最后一个字，颜色也一样灰。
现在：

| 情况 | 界面 | 颜色 |
| --- | --- | --- |
| 端口可达 | `连接正常` | `tokens.success`（深色 #61C554 / 浅色 #2E8B3F） |
| 不可达 | `连接异常：端口未开放（连接被拒绝）` | `tokens.danger` |

三点实现细节：

- **成败走一个布尔字段**（`ProbeOutcome { reachable, detail }`），不从文案里猜：
  改一次措辞，颜色就不该跟着错。
- **原因翻成人话**（`connect.rs::probe_reason`）：`Connection refused (os error 61)`
  这种原文对不熟悉的人等于没说。常见五类各给一句中文；系统给的是英文长句
  （域名解析）按关键字识别；其余照原文但**截到 48 字**——一整句英文解释会把对话框顶宽。
- 结论那段 `.wrap()`。横向布局里 `Label` 默认 `Extend` 不换行，这是老坑（说明文字也栽过）。
- 悬停补一句「只测试 TCP 端口是否可达，不校验账号密码」：按钮只做 TCP 探测，
  写成「连接正常」容易让人以为账号密码也验过了。

顺带修了 `probe_target`：地址**去掉 IPv6 方括号**再交给 `TcpStream::connect`，
否则 `[fe80::1]` 会被当域名解析，必然失败而地址其实没错。

### 2. 密码点：中文字体把 `•` 排成满格

这不是字号问题，是**字形宽度**。量出来的：

| 字体 | `•` 的前进宽度（13px 字号） |
| --- | --- |
| 冬青黑体（界面中文字体） | **13.00px = 1.00em** |
| Ubuntu-Light / Arial（拉丁） | 4.17px / 4.07px ≈ **0.32em** |

egui 把密码替换字符写死在 `epaint::text::PASSWORD_REPLACEMENT_CHAR = '•'`，没有开关；
走中文字体就是每个点占一格，一串密码散成「• • • •」。

做法：注册一个**只给密码框用**的字体族 `daisy-password`，链是 `[Ubuntu-Light, 中文字体]`。

- 不能用「把拉丁字体插到正文族最前面」这种省事的办法：那会把界面上所有字母都换成它的字形，
  而且垂直改正（`FontTweak`）是按中文字体算的，英文行会重新偏。
- `Ubuntu-Light` 是 egui 自带字体，字节已经编在二进制里，**不用额外读文件**；
  另起一个 `FontData` 实例（`Cow::Borrowed`，克隆只拷指针）而不是复用原键，
  避免把垂直改正带给「中文缺字回落」的那些符号。
- 实测点间距 **13pt → 4.7pt**（2x 截图量：9.37px / 2），点直径 2.1pt，间隙约 1.2 个点宽。

两个坑：

1. **族名不存在会 panic**。epaint 的 `Fonts::font` 对未知族是
   `panic!("FontFamily::{family:?} is not bound to any fonts")`，不是回退到默认。
   所以这个族**必须**在 `install_cjk_font` 里无条件装上——连「一个中文字体都没找到」
   的那条早退分支也要先 `set_fonts`。表单的行几何单测因此也先装字体。
2. **这一族不要挂 `y_offset_factor`**。点的墨迹本来就在行框正中（实测行框 15、
   墨迹中心 7.5），而按 `px_bounds` 算的改正量对 3px 的小字形不准——那是整像素对齐的，
   算出来的量又被 epaint `round_ui()` 取整，结果把点顶偏 1pt。这条是
   `password_dots_are_narrower_than_full_width` 抓出来的（它同时断言墨迹居中）。

### 3. 怎么验证

新增两个钩子（点按钮/敲键盘都被辅助功能权限拦着，只能让应用自己填）：

```bash
# 绿字：本地起一个可达端口
DAISY_DATA_DIR=/tmp/daisy-probe-ok DAISY_SMOKE_OPEN="edit-host:可达示例" \
DAISY_SMOKE_FORM_PASSWORD="correct horse battery staple" DAISY_SMOKE_PROBE=1 \
  ./target/debug/daisy-app
# 红字：把端口改成 1（连接被拒）
```

- 绿字 `连接正常` → `docs/probe-ok.png`；红字 `连接异常：端口未开放（连接被拒绝）` →
  `docs/probe-bad.png`（同一张截图里能同时看到密码点已收紧）。
- 单测：`host_form::probe_target_strips_ipv6_brackets`、`connect::probe_reasons_are_readable`、
  `connect::unknown_errors_are_shortened`、`fonts::password_dots_are_narrower_than_full_width`。

---

## 文件列表最后一行点不中 + 右键菜单太窄（2026-11-12）

用户原话：「红框这一行不容易被选中，定位下原因并修改一下，是不是含有中文的原因。
另外所有右键菜单稍微宽一点，太窄了不好看。」（附 SFTP 对话框截图，红框框住 `示例文档.pdf`）

### 1. 不是中文，是空白热区压住了最后一行

查下来和文件名一个字都没关系，是**行数 × 行高**这个算法漏了行间距：

```rust
// 改前
let content_height = total as f32 * ROW_HEIGHT;         // 3 × 26 = 78
let blank_top = area.top() + content_height.min(area.height());
```

而行与行之间还有 `item_spacing.y`（全局 8pt），最后一行的实际底边是
`3×26 + 2×8 = 94`。于是空白区从 78 开始，**压住最后一行 68..94 里的 78..94**——
一行才 26 高，等于只剩上面 10pt 能点。空白区是**后**注册的 `ui.interact`，
同一位置上它抢走 hover 与点击，表现就是「这一行怎么点都选不中」，右键也弹的是空白菜单。

为什么看起来像「只有这一行」：只有目录里条目少到内容比可视区短时，空白区才存在，
而那正是**最后一行**露在空白上方的时候。条目一多、需要滚动，问题就藏起来了。

改法：用 `ScrollArea` 自己报的内容高度，别自己乘：

```rust
let output = egui::ScrollArea::vertical()
    .id_salt("sftp-list")
    .show_rows(ui, ROW_HEIGHT, total, |ui, range| { … });
let content_bottom = area.top() + output.content_size.y;  // 含行间距
let blank_top = content_bottom.min(area.bottom());
```

**回归用例**（`the_blank_area_never_covers_the_last_row`）：三个文件（最后一个是中文名）
渲染两帧，断言 `blank.top() >= last_row.bottom()`，再在最后一行正中合成一次点击，
断言选中的就是那个中文文件。改前第一条就红。

两个测试上的坑，都写进用例注释了：窗口头几帧还在自适应尺寸与位置（第一帧行在 y=321、
第三帧才稳定在 y=241），不复用坐标会点空；`thread_local!` 上不能写 `///` 文档注释
（rustdoc 会警告「不为宏调用生成文档」）。

### 2. 右键菜单统一宽度

菜单宽度由最宽的一项决定，「复制 / 下载」这种两字菜单只有 70–90pt，一列项贴着边框，
像下拉框而不是菜单。新增 `views::menu(ui, add)`：`set_min_width(150)` + 左右内边距 14，
四处菜单（终端、主机行、分组、SFTP 行与空白）全部套上。实测宽度 **150pt**，
由 `context_menus_are_not_too_narrow` 钉住——它渲染的是真实的 `blank_menu`，
谁把 `views::menu` 去掉就会红。

## 终端键盘：Tab、Esc、方向键归终端（2026-11-12）

### 现象不是「某个键不好使」，是整个键盘哑掉

用户报了三件事：长按退格删不掉、接着敲什么都进不去、Tab 不能自动补全。
前两条看着像两个 bug，其实是**一条链**：焦点一离开终端，`handle_keyboard`
的 `response.has_focus()` 门就永远关着——退格发不出去，字母也发不出去。

焦点是怎么跑的：终端视图**从来没设过焦点锁**
（`grep set_focus_lock_filter crates/` 只有 `rdp_view.rs` 命中）。
`egui::Memory::begin_pass` 里那段逻辑于是照常生效：

```rust
crate::Key::Tab if !modifiers.any() => Some(FocusDirection::Next),
crate::Key::Escape if !modifiers.any() => { self.focused_widget = None; … }
```

- 按 Tab 想补全 → egui 当成「下一个控件」，终端当场失焦；
- 按 Esc → egui 直接把 `focused_widget` 置空，焦点**悬空**；
- 方向键 → 同上，拿去挪焦点（shell 的行内编辑也一起废掉）。

远端 RDP 视图早就吃过这个亏（见 `rdp_view.rs` 那段注释），终端漏了同一件事。

### 修法

`paint` 里只要本帧持有焦点就调 `lock_keys(ui.ctx(), response.id)`：

```rust
egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }
```

**必须每帧调**：`Memory::set_focus_lock_filter` 的守卫是
`had_focus_last_frame(id) && has_focus(id)`，一次性的调用会被后续帧丢掉。
从「请求焦点」到「锁装上」中间隔了两帧（第 1 帧只登记 `request_focus`，
第 2 帧才拿到焦点，第 3 帧才满足「上一帧也持有」），真实使用无感，写测试要补帧。

### 长按退格本身是好的

编码层没问题：egui 会把同一键的重复事件留在 `input.events` 里（只是打个
`repeat` 标记），`encode` 不看标记、每个都产出一个 `0x7F`。winit 在 macOS 上
也如实传 `isARepeat`。所以「删不掉」不是编码丢了重复事件，而是这些字节
压根没走到 `handle_key_events`——上面的焦点门。

### 回归用例（`crates/daisy-app/src/terminal.rs`）

| 用例 | 钉住什么 |
| --- | --- |
| `tab_reaches_the_shell_and_keeps_the_focus` | Tab 原样进链路，且焦点不动 |
| `shift_tab_stays_in_the_terminal` | Shift+Tab 发 `ESC[Z` |
| `escape_does_not_drop_the_focus` | Esc 进 shell（vim 靠它），焦点不悬空 |
| `arrow_keys_stay_in_the_terminal` | 上下左右发 CSI 序列，不挪焦点 |
| `holding_backspace_keeps_sending_del` | 同帧 5 个 repeat → 5 个 DEL |
| `backspace_repeat_survives_across_frames` | 跨帧重复同样每个都发 |

改前 `tab_*` 与 `escape_*` 两条是红的（链路收到空字节），加锁后转绿。
链路用 `RecordingLink` 假实现，直接断言写出去的字节——不受 shell 提示符、
行规程是否回显的影响。

## 终端里的中文：对齐与输入（2026-11-12）

### 一、对齐：汉字按格记账，字形却只有 1em

`ls -l` 里带中文名的行，文件名尾巴与上下行对不齐（用户截图红框正是这里）。

原因是渲染把一行**整段一次性排版**：位置 = 段首 + 字体排下来的累积宽度。
终端却是按格记账的——一个汉字占**两格**，而字体给的字形只有 1em
（14pt 下实测 28 物理像素，两格是 34）。差出来的 3 物理像素/字会累积到
同段后面每一个字符上，一行里汉字越多，后半截越靠左。

改法：把一段切成绘制单元（`run_pieces`）。

| 单元 | 怎么画 |
| --- | --- |
| 连续窄字符 | 仍合成一段，从段首列排版（等宽字体宽度对得上是前提） |
| 宽字符 | 单独画，位置 = `cell_origin(col)`，在自己的两格里水平居中 |

判定宽字符只用网格里已有的信息：**后一格是 `wide_spacer`**。不去猜 Unicode
宽度，免得和 alacritty 的记账方式打架（`WIDE_CHAR_SPACER` 是它写的）。

实测（截图逐列量）：`0123456789中文测试abcdefghij` 里四个汉字正好占 8 格，
`abcdefghij` 的起点比纯 ASCII 那行右移 137 物理像素，而每格 17 像素——8 格，准的。

汉字比两格窄 18%，居中后每边留 1.5 逻辑点的空。这是「不拉伸字形」的代价：
拉伸要做 mesh 顶点缩放，小字号会糊，不值当。iTerm2 之外的多数终端也这样。

### 二、输入：三条路，输入法走第三条

`encode` 原先只认两条路：`Event::Text`（普通字符）与 `Event::Key`（控制键）。
输入法的字两条都不走——它发 `Event::Ime`：打拼音的中间过程是 `Preedit`，
选定之后才是一个 `Commit`。

**还有一个更前面的坑：终端从没向系统申请过 IME。**
egui 只在 `PlatformOutput::ime` 有值时才让 winit 调 `set_ime_allowed(true)`：

```rust
// egui-winit/src/lib.rs
let allow_ime = ime.is_some();
if is_toggling_ime { window.set_ime_allowed(allow_ime); }
```

`TextEdit` 自己会填这一项（`builder.rs` 里 `o.ime = Some(IMEOutput{..})`），
终端是自绘控件，没人填 → IME 一直是关的。关着的时候系统仍会把按键交给
输入法，但应用这边一个字也收不到——正是「切了输入法也打不出字」。

两处都要补：

1. `terminal.rs::request_ime`：有焦点时每帧填 `output.ime`，
   `rect` = 终端画面、`cursor_rect` = 光标所在格（候选窗锚点）。
   失焦不填，egui 自动关掉 IME。
2. `input::ImeState`：`Commit` 原样写进 PTY，`Preedit` 只更新组合状态。

**组合状态必须跨帧记住**（挂在 `TerminalSession` 上）。组合期间还要挡住按键：
用户按退格是在改拼音、回车是选词，这些一个都不能进终端，否则会一边删拼音
一边删远端字符。这一条看着细，实际是「能输入中文」和「能舒服地输入中文」的分界。

组合串（Preedit）暂时不画在终端格子里——系统候选窗就在光标旁，够用。
真要做 inline preedit 再说，`TerminalSession::is_composing` 已经把状态抛出来了。

### 回归用例

| 层次 | 用例 |
| --- | --- |
| 切分 | `wide_char_becomes_its_own_piece`、`two_wide_chars_do_not_share_a_piece`、`narrow_run_keeps_its_start_column`、`hidden_becomes_space` |
| 输入法编码 | `ime_commit_reaches_the_terminal`、`keys_during_composition_do_not_reach_the_terminal`、`clearing_preedit_ends_composition`、`composition_does_not_swallow_commit` |
| 界面 | `focused_terminal_asks_for_ime`、`ime_commit_reaches_the_shell` |

前三组纯逻辑；界面两条走真实 `ctx.run_ui`，断言 `PlatformOutput::ime` 被填上、
以及 IME 提交的中文落到链路字节里。

## 终端字体可选（2026-11-12）

`[terminal] font_family` 这个字段从第一版就写在 `config.rs` 里，但**一直没人读**——
终端永远是 `FontFamily::Monospace` 里 egui 自带的那份 Hack。设置里也只有字号，
没有字体。这次把它接通，并把本机字体列进下拉。

### 枚举系统字体：只读三张表

macOS 的 `/System/Library/Fonts` 有 560MB（单个 `AppleSDGothicNeo.ttc` 就 53MB），
为了拿家族名把每个文件整读一遍，启动要多等几秒。

sfnt 的表目录在文件开头，需要的三张表都很小：

| 表 | 读多少 | 用途 |
| --- | --- | --- |
| `name` | 几百字节 ~ 几 KB | 家族名（id 16 优先，退回 1）、子家族名（17 / 2） |
| `post` | 前 16 字节 | `isFixedPitch`（偏移 12..16） |
| `cmap`/`hhea`/`hmtx` | 几十 KB | 只在上面那个标记为 0 时才读，实测宽度 |

实测：**304 个字体，0.03 秒**。`ttc` 按 `ttcf` 头里的 offsets 逐个 face 展开。

### 三个不写下来一定会再踩的坑

**① `isFixedPitch` 不可全信。** macOS 的 Monaco 标的是 0，可它明明等宽——
只信这个标记，最常用的终端字体之一就会从列表里消失。所以为 0 时再实测一遍：
取 `M` / `i` / `W` / `.` 四个字符的字形编号（`cmap` format 4 / 12），查 `hmtx`
里的前进宽度，四个全相等才算等宽。

**② 同族的字重会抢名字。** `Courier New.ttf` 与 `Courier New Bold.ttf` 的家族名
都是 "Courier New"，按文件名顺序 `Bold` 先被读到（空格 0x20 < 点 0x2E），
于是用户选「Courier New」拿到的是粗体。修法是去重时**Regular 优先**——
子家族名是 Regular / Book / Normal / Roman 的那份胜出。

**③ 系统的私有字体别列出来。** `.SF NS Mono`、`.Apple Color Emoji UI`、
`.ADT Slab Numeric` 这些以 `.` 开头的家族是系统内部用的，选了不会有预期效果。
按前缀过滤，列表从 379 项降到 304 项。

### 挂载顺序

```
Monospace = [ 用户选的系统字体, Hack(egui 自带), Ubuntu-Light, …, 中文字体 ]
```

中文字体**必须留在最后**：它的字形不是等宽的，放前面会让终端按格记账全乱。
用户选的字体如果本身带中文（如冬青黑体），中英混排的字重反而更统一；
选 `Courier New` 这种没有 CJK 的，汉字自动落到冬青黑体，列对齐不受影响
（宽字符本来就单独按格定位）。

### 选错了会怎样

不拦着用户选比例字体（有人就想拿它显示某些内容），但要给一句提示：

```rust
// fonts.rs::install_terminal_font 的返回值
Some(format!("「{family}」不是等宽字体，终端里中英混排会错位"))
```

应用层接到这句话弹 toast。找不到字体文件、读不出来同样是这条路。

### 生效链路

```
设置窗口改 config.terminal.font_family
  → sync_config 发现 config != applied_config
  → apply_config：字体变了才 ctx.set_fonts（重排所有文本、重建图集，代价不小）
  → sessions.set_appearance 重算 CellMetrics（"M" 宽度 → 新单元格尺寸）
```

只改字号不重装字体库；只改字体不重算别的。`terminal_font` 字段记住「已装的是哪一款」，
初值 `Some(None)` 对应启动时 `run_native` 已经装好的默认。

### 验证

`font_catalog` 5 条单测（表解析、扩展名、目录、Regular 判定、本机扫描），
外加真机两次：

- `config.toml` 写 `font_family = "Courier New"` → 终端立刻变成打字机字形，
  中文仍正常（截图核过），日志 `终端字体：Courier New（…/Courier New.ttf，等宽）`
  用的是 Regular 那份；
- 设置窗口「终端 → 字体」显示当前值 `Menlo`，下拉内含全部 304 项。

### 补记：列表行的标签与弹层高度（同日）

字体下拉第一版有两个毛病，都改在这条：

**① 「（非等宽）」当后缀太丑。** 括号里塞文字，字重和字号跟名字一样，
一列看下去像是名字的一部分。改成**徽标**——和主机列表的 SSH / RDP 同一套：

```rust
views::paint_badge(painter, left, center_y, "等宽", success_text, success_fill)
```

主机列表那份也顺手并到 `paint_badge`：同一界面里的小标签只能有一种度量
（10pt / 高 14 / 圆角 3 / 左右各 4pt 内边距），各画各的迟早出现 12pt 与 10pt 并排。

配色按「正向信号上色、背景噪声不上色」挑：等宽用成功色（和 SSH 一色系），
非等宽用弱色（`text_muted` + `bg_raised`）。本机 304 个字体里绝大多数是它，
染成告警色会吵得看不出重点。

**② 弹层里的行挤在一起、文字压到下一行。** 根因是在 `show_ui` 里调了
`ui.set_max_height(360.0)`：它缩的是当前 `Ui` 的 `max_rect`，而下拉内部本来就
有一个 `ScrollArea`（`ScrollArea::vertical().max_height(height)`），两者打架，
最后几行被排到视口外又画了出来。

高度只能走 `ComboBox::height()`，它才是传给内部那个 `ScrollArea` 的值。
另外行宽 `ui.available_width()` 要 `clamp` 一下：`ScrollArea` 在某些布局下会
报无穷大，直接拿去 `allocate_exact_size` 会把弹层撑爆。

**整行可点**：`font_row` 用一个 `allocate_exact_size(width, 22, Sense::click())`
包住整行，名字与徽标都画在它的 `painter` 上——不用 `selectable_value`，
那个的响应只包住文字，点徽标或行尾没反应。

回归用例 `font_rows_keep_their_height`：连画 6 行，断言每行推进 ≥ 22、
下一行起点不早于上一行终点（防「压扁」复发）。

## 换字体那一帧不能量单元格尺寸（2026-11-12）

用户报「切了字体再切回来，排版就乱了」——不是字坏了，是**列宽错了**。

### 现象与它的形状

同一屏里只有「按列定位」的东西错位，且**错得越多越靠右**：

- `ls` 两列里，右列被推到很右边；二进制文件名那行更远；
- 汉字之间被拉开成两三格（本该是两格），一串中文越往后越散；
- 行高也跟着变，上下行开始互相压。

三条都能由一个量解释：`CellMetrics::width` 比实际绘制字体宽了一档。
窄字符仍按绘制字体的步进排（所以左列看起来正常），而**每一段的起点**
是按 `col × metrics.width` 算的，宽字符更是直接画在 `cell_origin(col)` 上——
于是误差 ∝ 列号。截图实测：`Helvetica` 的 M = 11.66pt，内置 `Hack` = 8.44pt，
32 列处偏 103pt，中文两格间距从 16.9pt 变成 23.3pt，与观察完全对得上。

### 根因：`set_fonts` 是下一趟才生效的

```rust
// egui-0.36.2/src/context.rs
pub fn set_fonts(&self, font_definitions: FontDefinitions) {
    if update_fonts {
        self.memory_mut(|mem| mem.new_font_definitions = Some(font_definitions));
    }
}
```

新字体存在 `memory.new_font_definitions` 里，下一次 `begin_pass` 才换上。
`apply_config` 是「装字体 → 立刻 `set_appearance` 量 `'M'`」的顺序，
所以**每次换字体，量到的都是上一个字体**：

```
默认 Hack  →  切到 Helvetica：量到 Hack(8.44)   画 Helvetica → 全屏挤
Helvetica  →  切回默认：      量到 Helvetica(11.66) 画 Hack     → 全屏散
```

这正好解释为什么「先切走再切回来」反而更严重：切换过程中量错的那一次，
被留到了最终状态。只切一次、且两个字体宽度接近（如 `Courier New` 0.6001em
vs `Hack` 0.6021em）时，偏差 0.03px/列，肉眼看不出来——所以第一版测试没抓到。

### 修法：把「量」推迟一帧

```rust
// apply_config：只装字体 + 换配色，置标志
self.sessions.set_palette(mode.terminal_palette());
if remeasure {
    self.appearance_pending = true;
    ctx.request_repaint();
} else {
    self.sessions.set_font_size(ctx, self.config.terminal.font_size);
}

// ui() 开头（本趟 begin_pass 已经把新字体换上了，现在量才准）
if std::mem::take(&mut self.appearance_pending) {
    self.sessions.set_font_size(ui.ctx(), self.config.terminal.font_size);
}
```

配套把 `SessionManager::set_appearance` 拆成 `set_palette` 与 `set_font_size`：
配色随改随生效，尺寸必须等字体。这样换字体那一帧保持**旧字体 + 旧尺寸**
（自洽，只是慢一帧），下一帧新字体与新尺寸一起上，不会先按错的列宽
算一次行列数、把 SIGWINCH 发给 shell 再改一次。

### 回归

| 用例 | 钉住什么 |
| --- | --- |
| `cell_metrics_lag_behind_set_fonts_by_one_frame` | `set_fonts` 之后同一帧量到的是旧宽度；跑一帧才变。egui 时序改了会红 |
| `switching_fonts_keeps_the_grid_contents` | 换字体只改单元格尺寸，不动网格内容与列数 |

真机 A/B（`DAISY_SMOKE_FONTS`，同一份 `ls` 输出、同一个窗口）：

| 场景 | 截图 |
| --- | --- |
| 不换字体（基线） | `A` |
| 默认 → `Courier New` → 默认 | 与基线**逐字节相同** |
| 默认 → `Helvetica` → 默认 | 修复前错位（右列右移、汉字三格间距），修复后与基线**逐字节相同** |
| 默认 → `Helvetica` → `Courier New` → 默认 | 与基线**逐字节相同** |

「逐字节相同」是用 `md5` 比 PNG：像素级回到基线，说明最终状态没有残留。

### 无人值守怎么跑

```text
DAISY_SMOKE_FONTS="2600:Helvetica;5600:"   # 毫秒:字体名，空名字 = 回到内置默认
DAISY_SMOKE_TERM_INPUT='clear; printf "Movies                          歌词 - 星光下的诺言 .md\n"; printf "Applications                    OrbStack\n"\n'
```

要点是**内容先进网格、再换字体**：换字体只重排，不重画内容。若把 printf 放在
切换之后，测的就只是「新字体下排版对不对」，碰不到这条时序。

钩子走的是与设置窗口完全相同的路径（改 `config.terminal.font_family`
→ `sync_config` → `apply_config`），不是另开一条捷径。
