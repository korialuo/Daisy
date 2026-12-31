//! 设计系统：设计令牌 + 一组自绘控件。
//!
//! 视图层**不直接写颜色、圆角、字号、间距的数字**——一律从这里取。
//! 否则「调一次配色」要翻遍所有视图文件，改到第三个文件时前两个已经不一致了。
//!
//! # 为什么自绘控件
//!
//! egui 的默认控件是「能用的最小外观」：直角、等宽内边距、所有按钮一个样。
//! 想做出层次（主操作 / 次级 / 危险）和细节（左侧强调条、协议徽标、hover 过渡），
//! 与其和 `Widgets` 的五个状态位角力，不如直接用 `Painter` 画——
//! 位置、颜色、圆角全部可控，而且不依赖 egui 内部的样式推导规则。
//!
//! # 令牌从哪来
//!
//! [`apply`] 把当前令牌塞进 `Context` 的临时存储，控件用 [`tokens`] 取回。
//! 这样调用方不用一路传 `&Tokens`，也不会出现「同一个界面里两套色值」。

use egui::{
	Align2, Color32, Context, CornerRadius, FontId, Margin, Painter, Rect, Response, Sense, Shape,
	Stroke, StrokeKind, TextStyle, Ui, Vec2, pos2, vec2,
};

// ==================== 令牌 ====================

/// 深浅模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
	/// 深色（Daisy 默认）。
	Dark,
	/// 浅色。
	Light,
}

impl Mode {
	/// 当前模式是不是深色。
	#[must_use]
	pub fn is_dark(self) -> bool {
		matches!(self, Self::Dark)
	}
}

/// 字号层级。
///
/// 只留三级。层级一多，每个开发者都会挑一个「差不多」的，
/// 最后界面上出现 11.5 / 12 / 12.5 / 13 四种字号。
pub const FONT_XS: f32 = 11.0;
/// 正文、按钮、输入框。
pub const FONT_BASE: f32 = 13.0;
/// 区块标题。
pub const FONT_LG: f32 = 15.0;

/// 密码输入框的字体。
///
/// 掩码点 `•` 在中文里是满格宽（1em），一串密码看着像「每个点之间空一格」；
/// 这个字体族把点换成拉丁字形的 0.32em。具体见 `fonts::password_font`。
#[must_use]
pub fn password_font() -> FontId {
	crate::fonts::password_font(FONT_BASE)
}

/// 间距（4 的倍数）。
pub const GAP_XS: f32 = 4.0;
/// 元素之间。
pub const GAP_SM: f32 = 8.0;
/// 区块内部。
pub const GAP_MD: f32 = 12.0;

/// 单行工具栏控件（分段、下拉、胶囊）的统一高度。
pub const CONTROL_HEIGHT: f32 = 26.0;
/// 普通下拉菜单的最小宽度。
pub const SELECT_MENU_WIDTH: f32 = 108.0;
/// 带右侧比例标签的下拉菜单宽度（分辨率列表）。
pub const SELECT_MENU_WIDE_WIDTH: f32 = 152.0;

/// 小圆角：徽标、分段内的选中块。
pub const RADIUS_SM: u8 = 4;
/// 中圆角：按钮、输入框、列表行。
pub const RADIUS_MD: u8 = 6;
/// 大圆角：窗口、弹层。
pub const RADIUS_LG: u8 = 8;

/// 一套配色。
///
/// 字段分成三组：背景（由深到浅）、文字（由亮到暗）、语义色。
/// 语义色只用在意有所指的地方——所有按钮都上色等于没有重点。
#[derive(Debug, Clone, Copy)]
pub struct Tokens {
	/// 当前模式。
	pub mode: Mode,
	/// 最深的一层：终端画布、输入框内底。
	pub bg_deep: Color32,
	/// 表单输入框 / 下拉框底色。
	///
	/// 深色比窗口底 `bg_surface` 更深一档（但不像 `bg_deep` 那样纯黑），
	/// 配合 `border` 细描边形成清晰的输入区域；浅色用纯白，与灰底窗口区分。
	pub bg_input: Color32,
	/// 窗口底色。
	pub bg_base: Color32,
	/// 面板（侧边栏、标签栏）。
	pub bg_surface: Color32,
	/// 抬起的一层：主按钮、分段控件的选中块。
	pub bg_raised: Color32,
	/// 悬停底色。
	pub bg_hover: Color32,
	/// 选中底色。
	pub bg_active: Color32,
	/// 分段控件（segmented）的轨道底色——必须比选中块 `bg_raised` 深，
	/// 否则选中的白色滑块贴在轨道上看不出来。
	pub bg_track: Color32,
	/// 分隔线、控件描边。
	pub border: Color32,
	/// 更弱的分隔线（面板之间的接缝）。
	pub border_soft: Color32,
	/// 主要文字。
	pub text: Color32,
	/// 次级文字（列表项副标题）。
	pub text_dim: Color32,
	/// 弱文字（标签、状态栏）。
	pub text_muted: Color32,
	/// 极弱文字（占位符、禁用态）。
	pub text_faint: Color32,
	/// 强调色（选中指示、聚焦描边）。
	pub accent: Color32,
	/// 强调色的淡填充（协议徽标底）。
	pub accent_fill: Color32,
	/// 强调色上的文字。
	pub accent_text: Color32,
	/// 成功（连接正常）。
	pub success: Color32,
	/// 成功色的淡填充（SSH 徽标底）。
	pub success_fill: Color32,
	/// 成功色上的文字。
	pub success_text: Color32,
	/// 危险（删除、错误）。
	pub danger: Color32,
	/// 警告。
	pub warn: Color32,
}

impl Tokens {
	/// 深色。以 macOS 深色模式为基准调过对比度：
	/// 正文 `text` 对 `bg_base` 约 12:1，`text_dim` 约 5.5:1，
	/// 都高于 WCAG AA 的 4.5:1。
	#[must_use]
	pub fn dark() -> Self {
		Self {
			mode: Mode::Dark,
			bg_deep: Color32::from_rgb(0x14, 0x14, 0x16),
			bg_input: Color32::from_rgb(0x18, 0x18, 0x1B),
			bg_base: Color32::from_rgb(0x1C, 0x1C, 0x1E),
			bg_surface: Color32::from_rgb(0x21, 0x21, 0x24),
			bg_raised: Color32::from_rgb(0x2E, 0x2E, 0x34),
			bg_hover: Color32::from_rgb(0x2A, 0x2A, 0x2F),
			bg_active: Color32::from_rgb(0x26, 0x27, 0x2B),
			bg_track: Color32::from_rgb(0x14, 0x14, 0x16),
			border: Color32::from_rgb(0x33, 0x33, 0x3A),
			border_soft: Color32::from_rgb(0x2B, 0x2B, 0x31),
			text: Color32::from_rgb(0xED, 0xED, 0xF1),
			text_dim: Color32::from_rgb(0xC6, 0xC6, 0xCE),
			text_muted: Color32::from_rgb(0x8B, 0x8B, 0x95),
			text_faint: Color32::from_rgb(0x5E, 0x5E, 0x68),
			accent: Color32::from_rgb(0x5B, 0x9B, 0xF8),
			accent_fill: Color32::from_rgb(0x26, 0x34, 0x4A),
			accent_text: Color32::from_rgb(0x8F, 0xB8, 0xF0),
			success: Color32::from_rgb(0x61, 0xC5, 0x54),
			success_fill: Color32::from_rgb(0x1F, 0x3A, 0x30),
			success_text: Color32::from_rgb(0x8E, 0xD4, 0xB4),
			danger: Color32::from_rgb(0xE5, 0x67, 0x5C),
			warn: Color32::from_rgb(0xE0, 0xB3, 0x41),
		}
	}

	/// 浅色。参考 VS Code 默认浅色主题（中性灰 + 近黑字 + 蓝强调）：
	///
	/// - 层次：侧边栏 `bg_surface` #F3F3F3、标签栏 `bg_base` #E8E8E8、内容区
	///   `bg_deep` 纯白 #FFFFFF——与参考图一致的中性灰，不是冷蓝色调；
	/// - 文字：近黑 `text` #0D0D0D（白底 19.4:1，对灰底 14.7–17.5:1）、
	///   `text_dim` #262626、`text_muted` #4A4A4A、`text_faint` #737373——
	///   参考图里代码正文就是纯黑，整体再压深一档才够「黑得干净」；
	/// - 强调：参考图的关键词蓝 `accent` #0000FF（白底 8.6:1），徽标
	///   淡蓝底 `accent_fill` #ECF1FF + 深蓝字 `accent_text` #0000CC；
	/// - 描边 #DDDDDD（参考图侧栏分割线）、#E8E8E8；
	/// - 语义：绿 #388A34、红 #C62828、琥珀 #9A6700（VS Code 测试/错误配色）。
	#[must_use]
	pub fn light() -> Self {
		Self {
			mode: Mode::Light,
			bg_deep: Color32::from_rgb(0xFF, 0xFF, 0xFF),
			bg_input: Color32::from_rgb(0xFF, 0xFF, 0xFF),
			bg_base: Color32::from_rgb(0xE8, 0xE8, 0xE8),
			bg_surface: Color32::from_rgb(0xF3, 0xF3, 0xF3),
			bg_raised: Color32::from_rgb(0xFF, 0xFF, 0xFF),
			bg_hover: Color32::from_rgb(0xE9, 0xE9, 0xE9),
			bg_active: Color32::from_rgb(0xE0, 0xE0, 0xE0),
			bg_track: Color32::from_rgb(0xE3, 0xE3, 0xE3),
			border: Color32::from_rgb(0xDD, 0xDD, 0xDD),
			border_soft: Color32::from_rgb(0xE8, 0xE8, 0xE8),
			text: Color32::from_rgb(0x0D, 0x0D, 0x0D),
			text_dim: Color32::from_rgb(0x26, 0x26, 0x26),
			text_muted: Color32::from_rgb(0x4A, 0x4A, 0x4A),
			text_faint: Color32::from_rgb(0x73, 0x73, 0x73),
			accent: Color32::from_rgb(0x00, 0x00, 0xFF),
			accent_fill: Color32::from_rgb(0xEC, 0xF1, 0xFF),
			accent_text: Color32::from_rgb(0x00, 0x00, 0xCC),
			success: Color32::from_rgb(0x38, 0x8A, 0x34),
			success_fill: Color32::from_rgb(0xE5, 0xF2, 0xE2),
			success_text: Color32::from_rgb(0x2A, 0x7A, 0x2E),
			danger: Color32::from_rgb(0xC6, 0x28, 0x28),
			warn: Color32::from_rgb(0x9A, 0x67, 0x00),
		}
	}
}

/// 令牌在 `Context` 里的存储键。
fn tokens_key() -> egui::Id {
	egui::Id::new("daisy.design.tokens")
}

/// 取当前令牌。没初始化过时回退深色——总比 panic 好，
/// 而且在 egui 的 `Context::default()`（单测里大量出现）下也能正常工作。
#[must_use]
pub fn tokens(ctx: &Context) -> Tokens {
	ctx.data(|data| data.get_temp::<Tokens>(tokens_key()))
		.unwrap_or_else(Tokens::dark)
}

// ==================== 应用 ====================

/// 把配色与排版落进 egui 的样式。
///
/// `all_styles_mut` 会同时写深色和浅色两套 style——我们只用一套，
/// 两套写成一样才不会出现「系统切了外观、界面没跟着变」。
pub fn apply(ctx: &Context, mode: Mode) {
	let tokens = match mode {
		Mode::Dark => Tokens::dark(),
		Mode::Light => Tokens::light(),
	};
	ctx.data_mut(|data| data.insert_temp(tokens_key(), tokens));
	ctx.all_styles_mut(|style| style_from(&tokens, style));
}

/// 把令牌铺进一份 `Style`。抽出来是为了能单测——
/// `apply` 要 `Context`，而断言样式只需要一份 `Style`。
fn style_from(tokens: &Tokens, style: &mut egui::Style) {
	let visuals = &mut style.visuals;
	visuals.dark_mode = tokens.mode.is_dark();

	// ---- 字体渲染 ----
	// `text_options` 必须显式按当前模式写：egui 两套 style 自带的默认值不同
	// （浅色是 Off、深色是 2c−c²），而 `all_styles_mut` 把同一套浅色令牌写进
	// 两份 style 时，若系统是深色而应用内强制浅色，活跃 style 会带着深色那套
	// alpha 曲线去画浅底深字，再加上默认开启的亚像素分桶，小字发糊
	// （2026-12-29 真机反馈「浅色下字体不清晰」）。
	// 分桶（subpixel_binning）epaint 自己注明「让字看起来更糊」，这里关掉，
	// 拉丁字形直接落整像素，清晰度立竿见影；中文本来就不参与分桶。
	visuals.text_options = egui::epaint::TextOptions {
		color_transfer_function: if tokens.mode.is_dark() {
			egui::epaint::FontColorTransferFunction::DARK_MODE_DEFAULT
		} else {
			egui::epaint::FontColorTransferFunction::LIGHT_MODE_DEFAULT
		},
		subpixel_binning: false,
		..visuals.text_options
	};

	// ---- 面板与弹层 ----
	visuals.panel_fill = tokens.bg_base;
	visuals.window_fill = tokens.bg_surface;
	visuals.extreme_bg_color = tokens.bg_deep;
	visuals.faint_bg_color = tokens.bg_surface;
	visuals.code_bg_color = tokens.bg_deep;
	visuals.text_edit_bg_color = Some(tokens.bg_input);
	visuals.window_corner_radius = CornerRadius::same(RADIUS_LG);
	visuals.menu_corner_radius = CornerRadius::same(RADIUS_MD);
	visuals.window_stroke = Stroke::new(0.5, tokens.border);
	visuals.window_highlight_topmost = false;
	// 对话框用柔和投影把它从内容区托起来。主窗口不是 `egui::Window`，
	// 不会吃到这条，所以不会出现「窗口外围一圈脏影」。
	visuals.window_shadow = egui::epaint::Shadow {
		offset: [0, 10],
		blur: 28,
		spread: 0,
		color: Color32::from_black_alpha(if tokens.mode.is_dark() { 130 } else { 40 }),
	};
	visuals.popup_shadow = egui::epaint::Shadow {
		offset: [0, 6],
		blur: 20,
		spread: 0,
		color: Color32::from_black_alpha(if tokens.mode.is_dark() { 90 } else { 28 }),
	};

	// ---- 文字与语义色 ----
	visuals.override_text_color = Some(tokens.text);
	visuals.weak_text_color = Some(tokens.text_muted);
	visuals.hyperlink_color = tokens.accent;
	visuals.warn_fg_color = tokens.warn;
	visuals.error_fg_color = tokens.danger;
	visuals.selection.bg_fill = tokens.accent.gamma_multiply(0.30);
	visuals.selection.stroke = Stroke::new(1.0, tokens.text);
	visuals.disabled_alpha = 0.45;
	// 折叠箭头用竖线会显乱，我们的分组树自己画箭头
	visuals.indent_has_left_vline = false;
	// 按钮要画底：`ui.button` 的底色受这个开关控制，关掉会退化成一行裸文字
	// （设置里的「打开」、表单里的「测试连接」都会看不见边界）。
	// 主次之分交给自绘按钮，不靠「有没有底色」。
	visuals.button_frame = true;
	visuals.collapsing_header_frame = false;

	// ---- 控件五态 ----
	//
	// 关键决定：`weak_bg_fill`（按钮底）默认**透明**。
	// egui 默认给每个按钮一块灰底，这就是「满屏方块、分不出主次」的来源。
	// 现在只有悬停/按下才有底色，主操作由 [`filled_button`] 单独上色。
	let radius = CornerRadius::same(RADIUS_MD);
	let widgets = &mut visuals.widgets;

	widgets.noninteractive.corner_radius = radius;
	widgets.noninteractive.bg_fill = tokens.bg_base;
	widgets.noninteractive.weak_bg_fill = Color32::TRANSPARENT;
	// egui 的 `ui.separator()` 就用这条描边。设成 NONE 会让
	// 界面里所有分隔线（菜单分组、表单页脚）一起消失。
	widgets.noninteractive.bg_stroke = Stroke::new(0.5, tokens.border_soft);
	widgets.noninteractive.fg_stroke = Stroke::new(1.0, tokens.text);

	widgets.inactive.corner_radius = radius;
	widgets.inactive.bg_fill = tokens.bg_raised;
	// 必须留底：`ComboBox` 和普通 `ui.button`（设置里的「打开」、
	// 表单里的「测试连接」）都靠它画可点区域。设成透明会让它们
	// 退化成一行裸文字，用户看不出那是控件。
	// 主次不靠「有没有底色」区分——那是自绘按钮的事。
	widgets.inactive.weak_bg_fill = tokens.bg_raised;
	widgets.inactive.bg_stroke = Stroke::NONE;
	widgets.inactive.fg_stroke = Stroke::new(1.0, tokens.text_dim);

	widgets.hovered.corner_radius = radius;
	widgets.hovered.bg_fill = tokens.bg_hover;
	widgets.hovered.weak_bg_fill = tokens.bg_hover;
	widgets.hovered.bg_stroke = Stroke::NONE;
	widgets.hovered.fg_stroke = Stroke::new(1.0, tokens.text);

	widgets.active.corner_radius = radius;
	widgets.active.bg_fill = tokens.bg_active;
	widgets.active.weak_bg_fill = tokens.bg_active;
	widgets.active.bg_stroke = Stroke::NONE;
	widgets.active.fg_stroke = Stroke::new(1.0, tokens.text);

	widgets.open.corner_radius = radius;
	widgets.open.bg_fill = tokens.bg_hover;
	widgets.open.weak_bg_fill = tokens.bg_hover;
	widgets.open.bg_stroke = Stroke::NONE;
	widgets.open.fg_stroke = Stroke::new(1.0, tokens.text);

	// ---- 间距与排版 ----
	let spacing = &mut style.spacing;
	spacing.item_spacing = Vec2::new(GAP_SM, GAP_SM);
	spacing.button_padding = Vec2::new(10.0, 4.0);
	spacing.interact_size.y = 24.0;
	spacing.menu_margin = Margin::same(6);
	spacing.menu_spacing = 2.0;
	spacing.indent = 14.0;
	spacing.combo_height = 200.0;
	spacing.scroll.bar_width = 8.0;
	spacing.scroll.bar_inner_margin = 2.0;
	spacing.scroll.floating = true;

	style
		.text_styles
		.insert(TextStyle::Small, FontId::proportional(FONT_XS));
	style
		.text_styles
		.insert(TextStyle::Body, FontId::proportional(FONT_BASE));
	style
		.text_styles
		.insert(TextStyle::Button, FontId::proportional(FONT_BASE));
	style
		.text_styles
		.insert(TextStyle::Heading, FontId::proportional(FONT_LG));
}

// ==================== 自绘控件 ====================

/// 按钮的语义级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonKind {
	/// 主操作：有底色，文字最亮。
	Filled,
	/// 次级操作：平时透明，悬停才显底色。
	Ghost,
	/// 描边按钮：透明底 + 细描边，表单里的次级动作（测试连接、重新信任）。
	Outline,
	/// 危险操作：悬停时底色泛红。
	Danger,
}

impl ButtonKind {
	fn fill(self, tokens: &Tokens, hovered: bool) -> Color32 {
		match (self, hovered) {
			// 主操作是对话框里唯一的强调色块：保存 / 确定 / 新建隧道。
			// 悬停时向文字色轻混一档，有明确的按压反馈。
			(ButtonKind::Filled, false) => tokens.accent,
			(ButtonKind::Filled, true) => tokens.accent.lerp_to_gamma(tokens.text, 0.15),
			(ButtonKind::Ghost, false) => Color32::TRANSPARENT,
			(ButtonKind::Ghost, true) => tokens.bg_hover,
			(ButtonKind::Outline, false) => Color32::TRANSPARENT,
			(ButtonKind::Outline, true) => tokens.bg_hover,
			(ButtonKind::Danger, false) => Color32::TRANSPARENT,
			(ButtonKind::Danger, true) => tokens.danger.gamma_multiply(0.18),
		}
	}

	fn text_color(self, tokens: &Tokens) -> Color32 {
		match self {
			// 深色主题的强调色是亮蓝，配深色字才够对比；浅色蓝底用白字。
			ButtonKind::Filled => {
				if tokens.mode.is_dark() {
					tokens.bg_deep
				} else {
					Color32::WHITE
				}
			},
			ButtonKind::Ghost => tokens.text_muted,
			ButtonKind::Outline => tokens.text_dim,
			ButtonKind::Danger => tokens.text_muted,
		}
	}

	fn hover_text_color(self, tokens: &Tokens) -> Color32 {
		match self {
			ButtonKind::Filled => {
				if tokens.mode.is_dark() {
					tokens.bg_deep
				} else {
					Color32::WHITE
				}
			},
			ButtonKind::Danger => tokens.danger,
			_ => tokens.text,
		}
	}
}

/// 画一个按钮。
///
/// 宽度按文字算，不用 `add_sized`——等宽按钮会让「删除」和「新建」一样重，
/// 这正是原界面的问题之一。
fn button(ui: &mut Ui, text: &str, kind: ButtonKind, height: f32) -> Response {
	let tokens = tokens(ui.ctx());
	let font = FontId::proportional(FONT_BASE);
	let width = ui
		.painter()
		.layout_no_wrap(text.to_owned(), font.clone(), tokens.text)
		.size()
		.x + 20.0;
	let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());

	let enabled = ui.is_enabled();
	let hovered = enabled && response.hovered();
	let fill = if enabled {
		kind.fill(&tokens, hovered)
	} else {
		Color32::TRANSPARENT
	};
	let fg = if !enabled {
		tokens.text_faint
	} else if hovered {
		kind.hover_text_color(&tokens)
	} else {
		kind.text_color(&tokens)
	};

	let painter = ui.painter();
	if fill != Color32::TRANSPARENT {
		painter.rect_filled(rect, RADIUS_MD, fill);
	}
	if matches!(kind, ButtonKind::Outline) {
		let border = if !enabled {
			tokens.border_soft
		} else if hovered {
			tokens.border.lerp_to_gamma(tokens.text, 0.25)
		} else {
			tokens.border
		};
		painter.rect_stroke(
			rect,
			RADIUS_MD,
			Stroke::new(0.5, border),
			StrokeKind::Inside,
		);
	}
	painter.text(rect.center(), Align2::CENTER_CENTER, text, font, fg);
	response
}

/// 主操作按钮（新建、确定）。
pub fn filled_button(ui: &mut Ui, text: &str) -> Response {
	button(ui, text, ButtonKind::Filled, 28.0)
}

/// 次级按钮（取消、编辑、设置）。平时只有文字，悬停才显底。
pub fn ghost_button(ui: &mut Ui, text: &str) -> Response {
	button(ui, text, ButtonKind::Ghost, 26.0)
}

/// 危险按钮（删除）。平时与次级一致，悬停才泛红——
/// 常驻红色会让整个界面显得警报长鸣。
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
	button(ui, text, ButtonKind::Danger, 26.0)
}

/// 表单里的描边次按钮（测试连接、重新信任、检查更新）。
///
/// 与字段同高（28）：放进表单行不会把行距顶开；透明底 + 细描边，
/// 不和主操作按钮（保存/确定）抢视觉重点。
pub fn outline_small_button(ui: &mut Ui, text: &str) -> Response {
	button(ui, text, ButtonKind::Outline, 28.0)
}

/// 占满可用宽度的主按钮（侧边栏顶部的「新建主机」）。
///
/// 带一个左置加号：纯文字的满宽按钮在小面板里只是一块色块，
/// 有了图标才立刻读得出「新建」——这是整个侧边栏唯一的主操作，
/// 不该靠用户读文案才认出来。
pub fn block_button(ui: &mut Ui, text: &str) -> Response {
	let width = ui.available_width();
	block_button_sized(ui, text, width)
}

/// 指定宽度的主按钮，用于和别的按钮并排。
///
/// 并排时不能再用 `available_width()`：那一行里已经放进了一个按钮，
/// 剩下的宽度不足以放下主按钮自己的内容。
pub fn block_button_sized(ui: &mut Ui, text: &str, width: f32) -> Response {
	let tokens = tokens(ui.ctx());
	let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());

	let fill = if response.hovered() {
		tokens.bg_hover
	} else {
		tokens.bg_raised
	};
	let painter = ui.painter();
	painter.rect_filled(rect, RADIUS_MD, fill);

	let icon_rect =
		Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), Vec2::splat(11.0));
	icon_plus(painter, icon_rect, tokens.text_dim);
	painter.text(
		pos2(rect.left() + 32.0, rect.center().y),
		Align2::LEFT_CENTER,
		text,
		FontId::proportional(FONT_BASE),
		tokens.text,
	);
	response
}

/// 与 [`block_button`] 同高的次按钮：描边 + 居中文字，没有图标。
///
/// 「新建分组」原来只是搜索框右侧的一枚**裸加号**——读起来像「搜索选项」，
/// 谁也认不出它是新建分组。挪到主按钮旁边、四个字写全，才是一目了然。
///
/// 用描边而不是填充：同高的填充色块会和主按钮抢同等的分量，
/// 侧边栏就又回到「两个主操作」的老问题。
pub fn outline_button(ui: &mut Ui, text: &str, width: f32) -> Response {
	let tokens = tokens(ui.ctx());
	let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
	let hovered = response.hovered();

	let painter = ui.painter();
	if hovered {
		painter.rect_filled(rect, RADIUS_MD, tokens.bg_hover);
	}
	painter.rect_stroke(
		rect,
		RADIUS_MD,
		Stroke::new(1.0, tokens.border),
		StrokeKind::Inside,
	);
	painter.text(
		rect.center(),
		Align2::CENTER_CENTER,
		text,
		FontId::proportional(FONT_BASE),
		if hovered {
			tokens.text
		} else {
			tokens.text_dim
		},
	);
	response
}

/// 次按钮在并排行里需要的宽度：文字宽度 + 左右内边距。
///
/// 宽度按文字量出来而不是写死——换文案、换字体都不会把字挤掉。
pub fn outline_button_width(ui: &Ui, text: &str) -> f32 {
	let tokens = tokens(ui.ctx());
	let text_width = ui
		.painter()
		.layout_no_wrap(
			text.to_owned(),
			FontId::proportional(FONT_BASE),
			tokens.text,
		)
		.size()
		.x;
	text_width + 26.0
}

// ---- 图标 ----
//
// 一律用 `Painter` 画。中文字体（Hiragino Sans GB）没有 ▸ ▾ ⚙ 这些字形，
// 当文本打出来是方框（实测过）。线条还顺带保证了 1px 的一致描边。

/// 加号。
pub fn icon_plus(painter: &Painter, rect: Rect, color: Color32) {
	let center = rect.center();
	let arm = rect.width() * 0.42;
	let stroke = Stroke::new(1.4, color);
	painter.line_segment([center - vec2(0.0, arm), center + vec2(0.0, arm)], stroke);
	painter.line_segment([center - vec2(arm, 0.0), center + vec2(arm, 0.0)], stroke);
}

/// 放大镜。
pub fn icon_search(painter: &Painter, rect: Rect, color: Color32) {
	let stroke = Stroke::new(1.4, color);
	let radius = rect.width() * 0.32;
	let center = rect.center() - vec2(rect.width() * 0.08, rect.width() * 0.08);
	painter.circle_stroke(center, radius, stroke);
	let tail = center + vec2(radius * 0.72, radius * 0.72);
	painter.line_segment(
		[tail, tail + vec2(rect.width() * 0.18, rect.width() * 0.18)],
		stroke,
	);
}

/// 折叠箭头。`open` 为真时朝下（已展开），否则朝右。
pub fn icon_chevron(painter: &Painter, rect: Rect, color: Color32, open: bool) {
	let center = rect.center();
	let arm = rect.width() * 0.30;
	let stroke = Stroke::new(1.4, color);
	let points = if open {
		vec![
			center + vec2(-arm, -arm * 0.45),
			center + vec2(0.0, arm * 0.45),
			center + vec2(arm, -arm * 0.45),
		]
	} else {
		vec![
			center + vec2(-arm * 0.45, -arm),
			center + vec2(arm * 0.45, 0.0),
			center + vec2(-arm * 0.45, arm),
		]
	};
	painter.add(Shape::line(points, stroke));
}

/// 竖向箭头（下拉字段用）：`up` 为真朝上，否则朝下。
///
/// 与 [`icon_chevron`] 分开：那里的 `open` 是「展开/折叠树」的右/下切换，
/// 这里需要的是下拉菜单展开后箭头翻转，语义不同。
pub fn icon_chevron_vertical(painter: &Painter, rect: Rect, color: Color32, up: bool) {
	let center = rect.center();
	let arm = rect.width() * 0.32;
	let stroke = Stroke::new(1.5, color);
	let direction = if up { -1.0 } else { 1.0 };
	let points = vec![
		center + vec2(-arm, -arm * 0.40 * direction),
		center + vec2(0.0, arm * 0.40 * direction),
		center + vec2(arm, -arm * 0.40 * direction),
	];
	painter.add(Shape::line(points, stroke));
}

/// 关闭（×）。
///
/// `rect` 是**十字本身**的包围盒：笔画撑满它。别把点击区域直接传进来——
/// 点击区通常有 18~20pt，按 0.3 比例缩出来的十字只有 5pt，
/// 看起来像一粒灰点（实测标签页上就是这么缩小的）。
pub fn icon_close(painter: &Painter, rect: Rect, color: Color32) {
	let center = rect.center();
	let arm = rect.width() * 0.5;
	// 笔画随图形缩放：小图标用固定 1.4 会糊成一团（6pt 的十字配 1.4 的笔，
	// 中间几乎实心）。下限 1.0 保证再小也不会被抗锯齿吃掉。
	let stroke = Stroke::new((rect.width() * 0.18).clamp(1.0, 1.6), color);
	painter.line_segment([center + vec2(-arm, -arm), center + vec2(arm, arm)], stroke);
	painter.line_segment([center + vec2(-arm, arm), center + vec2(arm, -arm)], stroke);
}

// ==================== 复合控件 ====================

/// 分段控件（macOS 风格的 segmented control）。
///
/// 替代原来「两个 `selectable_value` 并排」——那两个选中时各自填一块蓝，
/// 看起来像两个独立按钮而不是同一个开关的两档。
///
/// 返回被点中的新索引。
pub fn segmented(ui: &mut Ui, labels: &[&str], selected: usize) -> Option<usize> {
	let tokens = tokens(ui.ctx());
	let height = CONTROL_HEIGHT;
	let width = ui.available_width();
	let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
	let painter = ui.painter();

	// 轨道用 bg_track 而不是 bg_deep：浅色下 bg_deep 是纯白，白色滑块
	// 贴在纯白轨道上就看不见选中态了（2026-12-29 浅色重调）。
	painter.rect_filled(rect, RADIUS_MD, tokens.bg_track);

	let padding = 2.0;
	let segment = (rect.width() - padding * 2.0) / labels.len() as f32;
	for (index, label) in labels.iter().enumerate() {
		let left = rect.left() + padding + segment * index as f32;
		let cell = Rect::from_min_size(
			pos2(left, rect.top() + padding),
			vec2(segment, rect.height() - padding * 2.0),
		);
		let is_selected = index == selected;
		let is_hovered = response
			.hover_pos()
			.is_some_and(|pointer| cell.contains(pointer));

		if is_selected {
			painter.rect_filled(cell, RADIUS_SM, tokens.bg_raised);
		} else if is_hovered {
			painter.rect_filled(cell, RADIUS_SM, tokens.bg_hover);
		}
		let color = if is_selected {
			tokens.text
		} else if is_hovered {
			tokens.text_dim
		} else {
			tokens.text_muted
		};
		painter.text(
			cell.center(),
			Align2::CENTER_CENTER,
			*label,
			FontId::proportional(FONT_XS + 1.0),
			color,
		);
	}

	if response.clicked()
		&& let Some(pointer) = response.interact_pointer_pos()
	{
		let offset = pointer.x - rect.left() - padding;
		if offset >= 0.0 {
			let index = (offset / segment) as usize;
			if index < labels.len() {
				return Some(index);
			}
		}
	}
	None
}

/// 搜索框：圆角底 + 左置放大镜 + 聚焦时强调描边。
pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str) -> Response {
	let tokens = tokens(ui.ctx());
	let inner = egui::Frame::NONE
		.fill(tokens.bg_deep)
		.corner_radius(RADIUS_MD)
		.inner_margin(Margin::symmetric(9, 5))
		.show(ui, |ui| {
			ui.horizontal(|ui| {
				ui.spacing_mut().item_spacing.x = 7.0;
				let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
				icon_search(ui.painter(), icon_rect, tokens.text_faint);
				ui.add(
					egui::TextEdit::singleline(text)
						.hint_text(hint)
						.frame(egui::Frame::NONE)
						.desired_width(f32::INFINITY),
				)
			})
			.inner
		});

	// 聚焦描边画在框外面——画在里面会被文字压住
	if inner.inner.has_focus() {
		ui.painter().rect_stroke(
			inner.response.rect,
			RADIUS_MD,
			Stroke::new(1.0, tokens.accent),
			StrokeKind::Inside,
		);
	}
	inner.inner
}

/// 一枚小胶囊按钮（成排的档位单选，如缩放模式）。
///
/// 和 [`segmented`] 的区别：segmented 是**占满宽度**的整块开关，
/// 胶囊是按内容宽度排开的一组，右边还能接别的东西（滑条、下拉框）。
///
/// 用它替代 `selectable_label`：后者选中时填的是 `selection.bg_fill`
/// （那是给文本选中用的强调色），一排按钮全蓝会盖过画面本身。
pub fn chip(ui: &mut Ui, label: &str, selected: bool) -> Response {
	let tokens = tokens(ui.ctx());
	let font = FontId::proportional(FONT_BASE);
	let width = ui
		.painter()
		.layout_no_wrap(label.to_owned(), font.clone(), tokens.text)
		.size()
		.x + 18.0;
	let (rect, response) = ui.allocate_exact_size(Vec2::new(width, CONTROL_HEIGHT), Sense::click());

	// 选中态用淡强调底 + 强调色文字：浅色下白底 chip 压在近白的工具栏上
	// 几乎看不见（2026-12-29 浅色重调）。
	let fill = if selected {
		tokens.accent_fill
	} else if response.hovered() {
		tokens.bg_hover
	} else {
		Color32::TRANSPARENT
	};
	if fill != Color32::TRANSPARENT {
		ui.painter().rect_filled(rect, RADIUS_SM, fill);
	}
	let color = if selected {
		tokens.accent_text
	} else if response.hovered() {
		tokens.text_dim
	} else {
		tokens.text_muted
	};
	ui.painter()
		.text(rect.center(), Align2::CENTER_CENTER, label, font, color);
	response
}

/// 自绘复选框：16px 圆角方框 + 强调色勾选态，整行（方框 + 文字）可点。
///
/// 不用 egui 原生 `checkbox`：原生控件跟着全局 `widgets` 配色走，在深色
/// 表单里只有一颗小灰勾，和输入框的视觉分量对不上。这里用与下拉字段
/// 同一套 `bg_input` + `border`，选中用强调蓝填充 + 勾号。
pub fn checkbox(ui: &mut Ui, checked: &mut bool, label: &str) -> Response {
	let tokens = tokens(ui.ctx());
	let font = FontId::proportional(FONT_BASE);
	let label_width = ui
		.painter()
		.layout_no_wrap(label.to_owned(), font.clone(), tokens.text)
		.size()
		.x;
	let (rect, response) =
		ui.allocate_exact_size(Vec2::new(16.0 + 8.0 + label_width, 28.0), Sense::click());
	let enabled = ui.is_enabled();
	let hovered = enabled && response.hovered();
	let box_rect = Rect::from_center_size(
		egui::pos2(rect.left() + 8.0, rect.center().y),
		Vec2::splat(16.0),
	);
	let painter = ui.painter();
	let fill = if *checked {
		if enabled {
			tokens.accent
		} else {
			tokens.text_faint
		}
	} else if hovered {
		tokens.bg_hover
	} else {
		tokens.bg_input
	};
	let border = if *checked {
		tokens.accent
	} else if hovered {
		tokens.border.lerp_to_gamma(tokens.text, 0.25)
	} else {
		tokens.border
	};
	painter.rect_filled(box_rect, RADIUS_SM, fill);
	painter.rect_stroke(
		box_rect,
		RADIUS_SM,
		Stroke::new(if *checked { 1.0 } else { 0.5 }, border),
		StrokeKind::Inside,
	);
	if *checked {
		let check_color = if tokens.mode.is_dark() {
			tokens.bg_deep
		} else {
			Color32::WHITE
		};
		let center = box_rect.center();
		let arm = box_rect.width() * 0.26;
		painter.add(Shape::line(
			vec![
				center + vec2(-arm, 0.0),
				center + vec2(-arm * 0.2, arm * 0.75),
				center + vec2(arm, -arm * 0.7),
			],
			Stroke::new(1.8, check_color),
		));
	}
	let text_color = if !enabled {
		tokens.text_faint
	} else {
		tokens.text
	};
	painter.text(
		egui::pos2(box_rect.right() + 8.0, rect.center().y),
		Align2::LEFT_CENTER,
		label,
		font,
		text_color,
	);
	if enabled && response.clicked() {
		*checked = !*checked;
	}
	response
}

/// 自绘单选框：16px 圆环 + 选中时强调色圆点，整行可点。
///
/// 返回值只用 `clicked()`：由调用方决定把值切到哪个选项（一组单选
/// 需要互斥更新），这里不自己改状态。
pub fn radio(ui: &mut Ui, selected: bool, label: &str) -> Response {
	let tokens = tokens(ui.ctx());
	let font = FontId::proportional(FONT_BASE);
	let label_width = ui
		.painter()
		.layout_no_wrap(label.to_owned(), font.clone(), tokens.text)
		.size()
		.x;
	let (rect, response) =
		ui.allocate_exact_size(Vec2::new(16.0 + 8.0 + label_width, 28.0), Sense::click());
	let enabled = ui.is_enabled();
	let hovered = enabled && response.hovered();
	let center = egui::pos2(rect.left() + 8.0, rect.center().y);
	let painter = ui.painter();
	painter.circle_filled(
		center,
		8.0,
		if selected || hovered {
			tokens.bg_input.lerp_to_gamma(tokens.text, 0.04)
		} else {
			tokens.bg_input
		},
	);
	painter.circle_stroke(
		center,
		8.0,
		Stroke::new(
			if selected { 1.5 } else { 1.0 },
			if !enabled {
				tokens.border_soft
			} else if selected {
				tokens.accent
			} else if hovered {
				tokens.border.lerp_to_gamma(tokens.text, 0.25)
			} else {
				tokens.border
			},
		),
	);
	if selected {
		painter.circle_filled(
			center,
			3.6,
			if enabled {
				tokens.accent
			} else {
				tokens.text_faint
			},
		);
	}
	let text_color = if !enabled {
		tokens.text_faint
	} else if selected || hovered {
		tokens.text
	} else {
		tokens.text_dim
	};
	painter.text(
		egui::pos2(center.x + 8.0 + 8.0, rect.center().y),
		Align2::LEFT_CENTER,
		label,
		font,
		text_color,
	);
	response
}

/// 工具栏控件前的弱化说明文字（如「分辨率」「放大」）。
pub fn toolbar_label(ui: &mut Ui, text: &str) -> Response {
	let color = tokens(ui.ctx()).text_muted;
	ui.label(egui::RichText::new(text).size(FONT_XS).color(color))
}

/// RDP 画面溢出时的滚动条样式。
///
/// 用实心占位滚动条（不浮在画面上）：既醒目，也把滚动条区域真正让出来，
/// 鼠标落在上面时不会再被下方的 RDP 画布当成远端点击；手柄用高对比前景色。
pub fn apply_rdp_scroll_style(ui: &mut Ui) {
	ui.spacing_mut().scroll = egui::style::ScrollStyle {
		floating: false,
		bar_width: 12.0,
		handle_min_length: 36.0,
		bar_inner_margin: 4.0,
		bar_outer_margin: 2.0,
		foreground_color: true,
		// 关闭滚动区四周的渐隐遮罩：它在画面边缘像一圈阴影，
		// 滚动条旁边不需要这种效果。
		fade: egui::style::ScrollFadeStyle {
			strength: 0.0,
			size: 0.0,
		},
		..egui::style::ScrollStyle::solid()
	};
}

/// 下拉菜单项：左侧选项名，右侧可选的小标签（如分辨率后面的「16:9」）。
pub fn menu_option(ui: &mut Ui, label: &str, tag: Option<&str>, selected: bool) -> Response {
	let tokens = tokens(ui.ctx());
	let height = 24.0;
	let width = ui.available_width();
	let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());

	let hovered = response.hovered();
	let fill = if selected {
		tokens.bg_raised
	} else if hovered {
		tokens.bg_hover
	} else {
		Color32::TRANSPARENT
	};
	let painter = ui.painter();
	if fill != Color32::TRANSPARENT {
		painter.rect_filled(rect, RADIUS_SM, fill);
	}

	let label_color = if selected || hovered {
		tokens.text
	} else {
		tokens.text_dim
	};
	painter.text(
		egui::pos2(rect.left() + 8.0, rect.center().y),
		Align2::LEFT_CENTER,
		label,
		FontId::proportional(FONT_BASE),
		label_color,
	);

	if let Some(tag) = tag {
		let tag_font = FontId::proportional(FONT_XS);
		let tag_width = painter
			.layout_no_wrap(tag.to_owned(), tag_font.clone(), tokens.text_muted)
			.size()
			.x + 10.0;
		let tag_rect = Rect::from_center_size(
			egui::pos2(rect.right() - 8.0 - tag_width / 2.0, rect.center().y),
			Vec2::new(tag_width, 16.0),
		);
		// 用 bg_active 而不是 bg_deep：浅色下白底 tag 压在白色选中行上看不见
		painter.rect_filled(tag_rect, RADIUS_SM, tokens.bg_active);
		painter.text(
			tag_rect.center(),
			Align2::CENTER_CENTER,
			tag,
			tag_font,
			tokens.text_muted,
		);
	}

	response
}

/// 下拉字段配置：[`select_field`] 的标签、当前值、提示与弹出菜单尺寸。
pub struct SelectField<'a> {
	/// 持久化 id 盐值（同一界面里多个字段必须不同）。
	pub id_salt: &'a str,
	/// 字段左侧的小标签（如「分辨率」「缩放」）。`None` 表示只有一个值。
	pub label: Option<&'a str>,
	/// 当前显示的值。
	pub value: &'a str,
	/// 悬停整块字段时显示的提示。
	pub tooltip: Option<&'a str>,
	/// 弹出菜单的最小宽度。
	pub menu_width: f32,
	/// 弹出菜单内容的最大高度（超出滚动）。
	pub menu_height: f32,
	/// 字段的固定宽度（表单里用来让右边缘对齐）。`None` 按内容自适应。
	///
	/// 值比这个宽度还长时仍会撑开，不会把文字裁掉。
	pub width: Option<f32>,
}

/// 工具栏下拉字段：一体化「标签 + 当前值 + 箭头」的圆角字段，点击弹出菜单。
///
/// 替代 egui 默认 `ComboBox`，也替代早先只有文字的透明胶囊——后者在深色
/// 工具栏上几乎没有控件边界，三个设置看起来像三行裸文字。现在每个字段
/// 有统一的可见层次：
///
/// - **默认**：`bg_raised` 底 + `border` 细描边，和面板底区分开；
/// - **悬停**：底色向正文色轻混一档、描边提亮，明确「可点」；
/// - **展开**：描边换成强调色、箭头翻转朝上；
/// - **禁用**：底色退回 `bg_surface`、文字变 `text_faint`。
///
/// `label` 是可选的前置小标签（如「分辨率」「缩放」），用弱化小字号；
/// `value` 是当前值，用正文色；`tooltip` 挂在整块字段上。
/// 字段宽度按内容自适应。`menu_height` 只限制菜单最大高度（超出滚动），
/// 不会把菜单撑高。
pub fn select_field<R>(
	ui: &mut Ui,
	field: SelectField<'_>,
	add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
	let SelectField {
		id_salt,
		label,
		value,
		tooltip,
		menu_width,
		menu_height,
		width: fixed_width,
	} = field;
	let tokens = tokens(ui.ctx());
	let enabled = ui.is_enabled();
	let value_font = FontId::proportional(FONT_BASE);
	let label_font = FontId::proportional(FONT_XS);
	let painter = ui.painter();
	let value_width = painter
		.layout_no_wrap(value.to_owned(), value_font.clone(), tokens.text)
		.size()
		.x;
	let label_width = label.map_or(0.0, |text| {
		painter
			.layout_no_wrap(text.to_owned(), label_font.clone(), tokens.text_muted)
			.size()
			.x
	});

	// 左内边距 + 标签(可选) + 标签与值间距 + 值 + 值与箭头间距 + 箭头 + 右内边距
	let padding_left = 10.0;
	let padding_right = 9.0;
	let label_gap = if label.is_some() { 7.0 } else { 0.0 };
	let arrow_gap = 7.0;
	let arrow_size = 9.0;
	let field_height = 28.0;
	let width = padding_left
		+ label_width
		+ label_gap
		+ value_width
		+ arrow_gap
		+ arrow_size
		+ padding_right;
	let width = fixed_width.map_or(width, |fixed| fixed.max(width));

	let (rect, _) = ui.allocate_exact_size(Vec2::new(width, field_height), Sense::hover());
	let response = ui.interact(rect, ui.make_persistent_id(id_salt), Sense::click());
	let popup_id = egui::Popup::default_response_id(&response);
	let is_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
	let hovered = enabled && response.hovered();
	if let Some(tooltip) = tooltip {
		let _ = response.clone().on_hover_text(tooltip);
	}

	let fill = if !enabled {
		tokens.bg_surface
	} else if is_open || hovered {
		tokens.bg_raised.lerp_to_gamma(tokens.text, 0.06)
	} else {
		tokens.bg_raised
	};
	let stroke_color = if !enabled {
		tokens.border_soft
	} else if is_open {
		tokens.accent
	} else if hovered {
		tokens.border.lerp_to_gamma(tokens.text, 0.25)
	} else {
		tokens.border
	};
	let stroke_width = if is_open { 1.0 } else { 0.5 };
	let painter = ui.painter();
	painter.rect_filled(rect, RADIUS_MD, fill);
	painter.rect_stroke(
		rect,
		RADIUS_MD,
		Stroke::new(stroke_width, stroke_color),
		StrokeKind::Inside,
	);

	let mut x = rect.left() + padding_left;
	if let Some(label) = label {
		painter.text(
			egui::pos2(x, rect.center().y),
			Align2::LEFT_CENTER,
			label,
			label_font,
			if enabled {
				// 比 `text_muted` 提一档：小字号压在 `bg_raised` 上不能太淡
				tokens.text_muted.lerp_to_gamma(tokens.text, 0.25)
			} else {
				tokens.text_faint
			},
		);
		x += label_width + label_gap;
	}
	let value_color = if !enabled {
		tokens.text_faint
	} else {
		tokens.text
	};
	painter.text(
		egui::pos2(x, rect.center().y),
		Align2::LEFT_CENTER,
		value,
		value_font,
		value_color,
	);
	let arrow_color = if !enabled {
		tokens.text_faint
	} else if is_open {
		tokens.accent
	} else {
		tokens.text_muted
	};
	let arrow_center = egui::pos2(
		rect.right() - padding_right - arrow_size / 2.0,
		rect.center().y,
	);
	icon_chevron_vertical(
		painter,
		Rect::from_center_size(arrow_center, Vec2::splat(arrow_size)),
		arrow_color,
		is_open,
	);

	if !enabled {
		return None;
	}

	egui::Popup::menu(&response)
		.width(width.max(menu_width))
		.close_behavior(egui::PopupCloseBehavior::CloseOnClick)
		.show(|ui| {
			ui.set_min_width(ui.available_width());
			egui::ScrollArea::vertical()
				.max_height(menu_height)
				.show(ui, |ui| {
					ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
					add_contents(ui)
				})
				.inner
		})
		.map(|inner| inner.inner)
}

/// 一行小字（状态栏、计数）。
pub fn caption(ui: &mut Ui, text: impl Into<String>, color: Color32) {
	ui.label(egui::RichText::new(text.into()).size(FONT_XS).color(color));
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 深色下正文与底色的对比度要够。
	///
	/// 用 WCAG 的相对亮度公式算——不是凭肉眼「看着还行」。
	/// 界面上最要紧的是列表正文，它掉到 4.5:1 以下就开始费眼。
	#[test]
	fn dark_text_contrast_meets_wcag_aa() {
		fn luminance(color: Color32) -> f32 {
			let channel = |value: u8| {
				let value = f32::from(value) / 255.0;
				if value <= 0.039_28 {
					value / 12.92
				} else {
					((value + 0.055) / 1.055).powf(2.4)
				}
			};
			0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
		}
		fn contrast(foreground: Color32, background: Color32) -> f32 {
			let a = luminance(foreground);
			let b = luminance(background);
			let (high, low) = if a > b { (a, b) } else { (b, a) };
			(high + 0.05) / (low + 0.05)
		}

		let tokens = Tokens::dark();
		for background in [tokens.bg_base, tokens.bg_surface, tokens.bg_active] {
			let ratio = contrast(tokens.text, background);
			assert!(ratio >= 4.5, "正文对比度只有 {ratio:.2}:1");
			let ratio = contrast(tokens.text_dim, background);
			assert!(ratio >= 4.5, "副标题对比度只有 {ratio:.2}:1");
		}
	}

	/// 浅色同样要过。两套主题只调一套是常见疏漏。
	#[test]
	fn light_text_contrast_meets_wcag_aa() {
		fn luminance(color: Color32) -> f32 {
			let channel = |value: u8| {
				let value = f32::from(value) / 255.0;
				if value <= 0.039_28 {
					value / 12.92
				} else {
					((value + 0.055) / 1.055).powf(2.4)
				}
			};
			0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
		}
		fn contrast(foreground: Color32, background: Color32) -> f32 {
			let a = luminance(foreground);
			let b = luminance(background);
			let (high, low) = if a > b { (a, b) } else { (b, a) };
			(high + 0.05) / (low + 0.05)
		}

		let tokens = Tokens::light();
		for background in [
			tokens.bg_deep,
			tokens.bg_base,
			tokens.bg_surface,
			tokens.bg_active,
			tokens.bg_track,
			tokens.bg_hover,
		] {
			let ratio = contrast(tokens.text, background);
			assert!(ratio >= 4.5, "正文对比度只有 {ratio:.2}:1");
			let ratio = contrast(tokens.text_dim, background);
			assert!(ratio >= 4.5, "副标题对比度只有 {ratio:.2}:1");
		}
		// 列表项的端点副标题用 text_muted，压在侧边栏底上也要过 AA
		for background in [tokens.bg_surface, tokens.bg_active] {
			let ratio = contrast(tokens.text_muted, background);
			assert!(ratio >= 4.5, "弱文字对比度只有 {ratio:.2}:1");
		}
	}

	/// 按钮的三种语义级别必须真的长得不一样。
	///
	/// 原界面的问题就是「删除」和「新建」一个样。这条用例钉住：
	/// 主操作有底色、次级透明、危险只在悬停时泛红。
	#[test]
	fn button_kinds_are_visually_distinct() {
		let tokens = Tokens::dark();
		assert_ne!(
			ButtonKind::Filled.fill(&tokens, false),
			Color32::TRANSPARENT,
			"主操作必须自带底色"
		);
		assert_eq!(
			ButtonKind::Ghost.fill(&tokens, false),
			Color32::TRANSPARENT,
			"次级按钮平时不该有底色"
		);
		assert_eq!(
			ButtonKind::Danger.fill(&tokens, false),
			Color32::TRANSPARENT,
			"危险按钮平时不该常驻红色"
		);
		assert_ne!(
			ButtonKind::Danger.hover_text_color(&tokens),
			ButtonKind::Ghost.hover_text_color(&tokens),
			"删除悬停要看得出是危险操作"
		);
	}

	/// 样式铺完后，原生控件必须保留可辨认的底色。
	///
	/// 这条钉住两个真踩过的坑：
	/// - 把 `weak_bg_fill` 设成透明，`ComboBox`、`ui.button`（设置里的
	///   「打开」、表单里的「测试连接」）就退化成一串裸文字，看不出能点；
	/// - 把 `button_frame` 关掉，`Button` 干脆不画底，同上。
	///
	/// 主次之分交给自绘按钮（[`filled_button`] / [`ghost_button`]），
	/// 不靠「原生控件有没有底色」。
	#[test]
	fn style_keeps_native_controls_visible() {
		let mut style = egui::Style::default();
		style_from(&Tokens::dark(), &mut style);

		assert_eq!(
			style.visuals.widgets.inactive.weak_bg_fill,
			Tokens::dark().bg_raised,
			"下拉框和普通按钮都靠这个底色才看得出是控件"
		);
		assert!(
			style.visuals.button_frame,
			"关掉它，`ui.button` 会退化成一行裸文字"
		);
		assert_eq!(
			style.visuals.widgets.inactive.corner_radius,
			CornerRadius::same(RADIUS_MD)
		);
		assert_eq!(style.visuals.panel_fill, Tokens::dark().bg_base);
	}

	/// `ui.separator()` 用 `noninteractive.bg_stroke` 画线。
	///
	/// 设成 `Stroke::NONE` 会让界面里**所有**分隔线一起消失——
	/// 菜单分组、表单页脚的分界都会没了，而且不会有任何报错。
	#[test]
	fn separator_stroke_is_not_none() {
		let mut style = egui::Style::default();
		style_from(&Tokens::dark(), &mut style);
		assert!(
			style.visuals.widgets.noninteractive.bg_stroke.width > 0.0,
			"separator 会整条消失"
		);
	}

	/// 字体渲染参数必须跟着令牌模式走：浅色用 `LIGHT_MODE_DEFAULT` 的 alpha
	/// 曲线、深色用 `DARK_MODE_DEFAULT`，并关掉会让小字发糊的亚像素分桶。
	#[test]
	fn text_options_follow_theme() {
		let mut style = egui::Style::default();
		style_from(&Tokens::light(), &mut style);
		assert_eq!(
			style.visuals.text_options.color_transfer_function,
			egui::epaint::FontColorTransferFunction::LIGHT_MODE_DEFAULT
		);
		assert!(!style.visuals.text_options.subpixel_binning, "分桶让字发糊");

		let mut style = egui::Style::default();
		style_from(&Tokens::dark(), &mut style);
		assert_eq!(
			style.visuals.text_options.color_transfer_function,
			egui::epaint::FontColorTransferFunction::DARK_MODE_DEFAULT
		);
		assert!(!style.visuals.text_options.subpixel_binning);
	}

	/// 没初始化过令牌时也不能炸。
	#[test]
	fn tokens_fall_back_to_dark() {
		let ctx = Context::default();
		assert_eq!(tokens(&ctx).mode, Mode::Dark);
	}

	/// 浅色主题参考 VS Code 默认浅色主题：中性灰侧边栏 #F3F3F3、标签栏
	/// #E8E8E8、内容区纯白、近黑正文 #1F1F1F、强调蓝 #0000FF。
	#[test]
	fn light_theme_matches_vscode_light_reference() {
		let tokens = Tokens::light();
		assert_eq!(tokens.bg_deep, Color32::from_rgb(0xFF, 0xFF, 0xFF));
		assert_eq!(tokens.bg_base, Color32::from_rgb(0xE8, 0xE8, 0xE8));
		assert_eq!(tokens.bg_surface, Color32::from_rgb(0xF3, 0xF3, 0xF3));
		assert_eq!(tokens.bg_raised, Color32::from_rgb(0xFF, 0xFF, 0xFF));
		assert_eq!(tokens.border, Color32::from_rgb(0xDD, 0xDD, 0xDD));
		assert_eq!(tokens.text, Color32::from_rgb(0x0D, 0x0D, 0x0D));
		assert_eq!(tokens.text_dim, Color32::from_rgb(0x26, 0x26, 0x26));
		assert_eq!(tokens.text_muted, Color32::from_rgb(0x4A, 0x4A, 0x4A));
		assert_eq!(tokens.accent, Color32::from_rgb(0x00, 0x00, 0xFF));
		// 参考图是三段中性灰：侧栏亮于标签栏、内容区最亮（白）
		let brightness = |c: Color32| u32::from(c.r()) + u32::from(c.g()) + u32::from(c.b());
		assert!(brightness(tokens.bg_deep) > brightness(tokens.bg_surface));
		assert!(brightness(tokens.bg_surface) > brightness(tokens.bg_base));
		// 分段控件：轨道必须比选中块（bg_raised）深，否则滑块看不见
		assert!(
			brightness(tokens.bg_track) < brightness(tokens.bg_raised),
			"浅色下分段轨道应深于选中滑块"
		);
		assert!(
			brightness(tokens.bg_hover) > brightness(tokens.bg_track),
			"悬停应比轨道更浅，扫过未选中段时才有反馈"
		);
	}

	/// 深浅两套必须真的不同，否则「跟随系统」等于没做。
	#[test]
	fn modes_differ() {
		let dark = Tokens::dark();
		let light = Tokens::light();
		assert_ne!(dark.bg_base, light.bg_base);
		assert_ne!(dark.text, light.text);
		assert!(dark.mode.is_dark());
		assert!(!light.mode.is_dark());
	}
}
