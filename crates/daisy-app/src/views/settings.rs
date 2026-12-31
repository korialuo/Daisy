//! 设置窗口。
//!
//! 窗口只改 [`AppConfig`] 的值，**不自己落盘也不自己生效**——
//! 应用层每帧比对配置是否变化，变了就保存 + 应用。这样「改动即时生效」
//! 只有一条路径，不会出现窗口里改了、运行时没跟上的分叉。

use std::path::Path;

use daisy_core::config::{AppConfig, Theme};

use crate::design;

/// 设置页控件列的宽度。
///
/// 下拉框按内容自适应，会出现 60 / 90 / 80 三种宽度，一列看过去参差不齐；
/// 统一宽度之后右边缘对齐，顺带把「数字框贴着左边、右边空一大片」也治了。
const CONTROL_WIDTH: f32 = 240.0;

/// 终端字体下拉里「不指定」那一项的文案。
const DEFAULT_FONT_LABEL: &str = "默认（Hack）";

/// 「中文回退」下拉里表示不指定、跟随系统的那一项。
///
/// 与 [`DEFAULT_FONT_LABEL`] 分开命名：西文那一项落到 egui 自带的 Hack，
/// 中文这一项落到平台自带中文字体，两个「默认」不是同一件事。
const CJK_FOLLOW_SYSTEM_LABEL: &str = "跟随系统";

/// 配置里存的字体名在当前界面字体下显示不出来时的替代文案。
///
/// 这类名字只可能是阿拉伯文 / 天城文等本地化家族名（现在已经从列表里过滤掉了），
/// 但更早的配置可能已经存进去，选中框不能跟着显示成方块。
const UNKNOWN_FONT_LABEL: &str = "未知字体（名称无法显示）";

/// 字体下拉弹层的高度（逻辑点）。
///
/// 本机三百多个字体，列表必须能滚；弹层高度定死，滚动条才落在弹层里而不是
/// 把整个窗口顶长。
const FONT_MENU_HEIGHT: f32 = 320.0;

/// 字体下拉的可见列表。
///
/// macOS 上有一批字体在 `name` 表里只有本地化名（阿拉伯文、天城文……），
/// 界面字体没有那些字形，列出来就是一排方块。用 egui 的字形覆盖判断筛掉——
/// 跟实际渲染是同一套字体，不会出现「以为能显示、实际是方块」的偏差。
///
/// 缓存一次就够：界面字体是编译期固定的（设置里只能改终端字体、字号、缩放），
/// 字号变化不影响字形覆盖。
fn visible_fonts(
	ctx: &egui::Context,
	body: &egui::FontId,
) -> &'static [&'static crate::font_catalog::SystemFont] {
	use std::sync::OnceLock;
	static CACHE: OnceLock<Vec<&'static crate::font_catalog::SystemFont>> = OnceLock::new();
	if let Some(list) = CACHE.get() {
		return list;
	}

	let all = crate::font_catalog::all();
	let list = crate::font_catalog::retain_displayable(all, |name| {
		ctx.fonts_mut(|fonts| fonts.has_glyphs(body, name))
	});
	if all.len() != list.len() {
		tracing::debug!(
			hidden = all.len() - list.len(),
			"字体下拉：隐藏了名字无法显示的字体（阿拉伯文 / 天城文等本地化家族名）"
		);
	}
	let _ = CACHE.set(list);
	CACHE.get().map_or(&[], Vec::as_slice)
}

/// 字体下拉里的一行：名字 + 「等宽 / 非等宽」徽标，**整行都能点**。///
/// 不用 `selectable_value`：它的响应只包住文字，点徽标或行尾没反应；而且
/// 徽标得跟名字排在一行，纯文本的选中项塞不进第二段样式。
fn font_row(ui: &mut egui::Ui, label: &str, monospaced: bool, selected: bool) -> bool {
	let tokens = crate::design::tokens(ui.ctx());
	let height = 22.0;
	// 下拉里的 `ScrollArea` 在某些布局下会把可用宽度报成无穷大，
	// 直接拿去 allocate 会让弹层宽度炸开
	let width = ui.available_width().clamp(120.0, 640.0);
	let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());

	if selected {
		ui.painter().rect_filled(rect, 4, tokens.bg_active);
	} else if response.hovered() {
		ui.painter().rect_filled(rect, 4, tokens.bg_hover);
	}

	let color = if selected {
		tokens.text
	} else {
		tokens.text_dim
	};
	let name_left = rect.left() + 8.0;
	let galley =
		ui.painter()
			.layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.0), color);
	ui.painter().galley(
		egui::pos2(name_left, rect.center().y - galley.size().y * 0.5),
		galley.clone(),
		color,
	);

	// 与主机列表的 SSH / RDP 徽标同一套度量：等宽用成功色（和 SSH 一个色系），
	// 非等宽用弱色——列表里绝大多数都是它，染成告警色会吵得看不出重点
	let (fg, bg, tag) = if monospaced {
		(tokens.success_text, tokens.success_fill, "等宽")
	} else {
		(tokens.text_muted, tokens.bg_raised, "非等宽")
	};
	super::paint_badge(
		ui.painter(),
		name_left + galley.size().x + 6.0,
		rect.center().y,
		tag,
		fg,
		bg,
	);

	// 名字长了会在弹层边缘被裁：悬停给全名
	response.on_hover_text(label).clicked()
}

/// 一个字体下拉：首项是「不指定」，其余是本机已安装字体（等宽在前）。
///
/// 西文字体与中文回退两个下拉共用这一份实现，差别只在绑定的字段与 id。
fn font_combo(
	ui: &mut egui::Ui,
	id_salt: &str,
	fallback_label: &str,
	fonts: &'static [&'static crate::font_catalog::SystemFont],
	body: &egui::FontId,
	current: &mut Option<String>,
) {
	// 历史配置里可能存着名字显示不了的家族名（过滤前列表里还选得到），
	// 照原样显示的话选中框里也是方块，换成可读的占位文案。
	let shown = current.clone().unwrap_or_else(|| fallback_label.to_owned());
	let shown = if ui.ctx().fonts_mut(|fonts| fonts.has_glyphs(body, &shown)) {
		shown
	} else {
		UNKNOWN_FONT_LABEL.to_owned()
	};

	design::select_field(
		ui,
		design::SelectField {
			id_salt,
			label: None,
			value: &shown,
			tooltip: None,
			menu_width: CONTROL_WIDTH,
			menu_height: FONT_MENU_HEIGHT,
			width: Some(CONTROL_WIDTH),
		},
		|ui| {
			ui.spacing_mut().item_spacing.y = 2.0;

			if font_row(ui, fallback_label, true, current.is_none()) {
				*current = None;
				ui.close();
			}
			for font in fonts {
				let selected = current.as_deref() == Some(font.family.as_str());
				if font_row(ui, font.family.as_str(), font.monospaced, selected) {
					*current = Some(font.family.clone());
					ui.close();
				}
			}
		},
	);
}

/// 设置窗口本帧的结局。
pub enum SettingsOutcome {
	/// 仍在编辑。
	Open,
	/// 用户关闭了窗口。
	Closed,
	/// 请求在系统文件管理器里打开日志目录。
	///
	/// 做成动作而不是直接 `Command::spawn`：视图不碰外部程序，
	/// 失败提示也归应用层统一弹。
	OpenLogDir,
	/// 请求检查更新。
	CheckUpdate,
	/// 请求下载已发现的新版本。
	DownloadUpdate,
	/// 请求用已下载好的新版本替换并重启。
	InstallUpdate,
}

/// 设置页「关于」里显示的更新状态（视图层只读）。
///
/// 与 `update::Phase` 分开：视图不依赖更新器的内部类型，只认这几种展示形态。
pub enum UpdateView<'a> {
	Idle,
	Checking,
	UpToDate,
	Available {
		version: &'a str,
		notes: &'a str,
	},
	Downloading {
		version: &'a str,
		done: u64,
		total: u64,
	},
	Ready {
		version: &'a str,
	},
	Installing,
	Failed {
		message: &'a str,
	},
}

/// 发布说明节选：最多 400 字，超出截断加省略号。
fn release_notes_excerpt(notes: &str) -> String {
	const MAX: usize = 400;
	let trimmed = notes.trim();
	if trimmed.chars().count() <= MAX {
		trimmed.to_string()
	} else {
		let mut out: String = trimmed.chars().take(MAX).collect();
		out.push('…');
		out
	}
}

/// 画设置窗口。
pub fn ui(
	ctx: &egui::Context,
	config: &mut AppConfig,
	log_dir: &Path,
	update: &UpdateView<'_>,
) -> SettingsOutcome {
	let mut open = true;
	let mut open_log_dir = false;
	let mut check_update = false;
	let mut download_update = false;
	let mut install_update = false;
	super::dialog(ctx, "设置", [420.0, 745.0], &mut open, |ui| {
		egui::ScrollArea::vertical().show(ui, |ui| {
			ui.spacing_mut().item_spacing.y = super::ROW_GAP;
			super::section(ui, "外观");

			super::field_ui(ui, "主题", |ui| {
				design::select_field(
					ui,
					design::SelectField {
						id_salt: "theme",
						label: None,
						value: theme_label(config.theme),
						tooltip: None,
						menu_width: CONTROL_WIDTH,
						menu_height: 120.0,
						width: Some(CONTROL_WIDTH),
					},
					|ui| {
						ui.spacing_mut().item_spacing.y = 2.0;
						for theme in [Theme::System, Theme::Light, Theme::Dark] {
							let selected = config.theme == theme;
							if design::menu_option(ui, theme_label(theme), None, selected).clicked()
								&& !selected
							{
								config.theme = theme;
							}
						}
					},
				);
			});
			super::hint(ui, "「跟随系统」在每次应用设置时重新探测。");

			super::field(ui, "界面缩放", |ui| {
				super::number_row(
					ui,
					CONTROL_WIDTH,
					egui::DragValue::new(&mut config.ui_scale)
						.range(0.5..=3.0)
						.speed(0.01)
						.fixed_decimals(2),
				)
			});
			super::hint(ui, "相对系统 DPI 的倍率，1.00 为默认。");

			super::section(ui, "终端");

			super::field_ui(ui, "西文字体", |ui| {
				// 在弹层外面算：`show_ui` 的闭包只在下拉展开时执行，放里面的话
				// 不点开就永远不计算。`visible_fonts` 内部有缓存，每帧只是取一次 OnceLock。
				let body = egui::TextStyle::Body.resolve(ui.style());
				let fonts = visible_fonts(ui.ctx(), &body);
				font_combo(
					ui,
					"terminal_font",
					DEFAULT_FONT_LABEL,
					fonts,
					&body,
					&mut config.terminal.font_family,
				);
			});
			super::hint(ui, "本机已安装的字体，等宽在前；管终端里的西文字形。");

			// 中英分开选：egui 的字体族是有序回退链，逐个字形挑第一个有该字的
			// 字体，所以「西文一个、中文另一个」不需要额外机制。终端这边更宽松——
			// 列宽只按西文的 `'M'` 量，宽字符又是逐格居中绘制。
			super::field_ui(ui, "中文回退", |ui| {
				let body = egui::TextStyle::Body.resolve(ui.style());
				let fonts = visible_fonts(ui.ctx(), &body);
				font_combo(
					ui,
					"terminal_cjk_font",
					CJK_FOLLOW_SYSTEM_LABEL,
					fonts,
					&body,
					&mut config.terminal.cjk_font,
				);
			});
			super::hint(
				ui,
				"只影响终端里的中文字形，界面字体不变；选到没有汉字的字体（如纯拉丁字体）会提示并回退。",
			);

			super::field(ui, "字号", |ui| {
				super::number_row(
					ui,
					CONTROL_WIDTH,
					egui::DragValue::new(&mut config.terminal.font_size)
						.range(6.0..=48.0)
						.speed(0.1)
						.fixed_decimals(1),
				)
			});

			super::field(ui, "回滚行数", |ui| {
				super::number_row(
					ui,
					CONTROL_WIDTH,
					// 范围与校验共用同一份常量（见 `daisy_core::config::SCROLLBACK_RANGE`），
					// 免得界面放得开、校验又拒掉
					egui::DragValue::new(&mut config.terminal.scrollback)
						.range(
							*daisy_core::config::SCROLLBACK_RANGE.start()
								..=*daisy_core::config::SCROLLBACK_RANGE.end(),
						)
						.speed(50),
				)
			});
			super::hint(
				ui,
				"能往回翻多少行。改小会立刻丢掉已有会话里超出的旧行；每行约占「列数 × 24 字节」，越大越吃内存。",
			);

			super::field_ui(ui, "光标", |ui| {
				let cursor_label = match config.terminal.cursor_style.as_str() {
					"bar" => "竖线",
					"underline" => "下划线",
					_ => "方块",
				};
				design::select_field(
					ui,
					design::SelectField {
						id_salt: "cursor_style",
						label: None,
						value: cursor_label,
						tooltip: None,
						menu_width: CONTROL_WIDTH,
						menu_height: 160.0,
						width: Some(CONTROL_WIDTH),
					},
					|ui| {
						ui.spacing_mut().item_spacing.y = 2.0;
						for (value, label) in
							[("block", "方块"), ("bar", "竖线"), ("underline", "下划线")]
						{
							let selected = config.terminal.cursor_style == value;
							if design::menu_option(ui, label, None, selected).clicked()
								&& !selected
							{
								config.terminal.cursor_style = value.to_string();
							}
						}
					},
				);
			});

			super::section(ui, "日志");

			super::field_ui(ui, "级别", |ui| {
				let current_level = config.log_level.clone();
				design::select_field(
					ui,
					design::SelectField {
						id_salt: "log_level",
						label: None,
						value: &current_level,
						tooltip: None,
						menu_width: CONTROL_WIDTH,
						menu_height: 180.0,
						width: Some(CONTROL_WIDTH),
					},
					|ui| {
						ui.spacing_mut().item_spacing.y = 2.0;
						for level in ["trace", "debug", "info", "warn", "error"] {
							let selected = config.log_level == level;
							if design::menu_option(ui, level, None, selected).clicked()
								&& !selected
							{
								config.log_level = level.to_string();
							}
						}
					},
				);
			});
			super::hint(ui, "改动立即生效，并写入 config.toml。");

			super::field_ui(ui, "目录", |ui| {
				if design::outline_small_button(ui, "打开").clicked() {
					open_log_dir = true;
				}
			});
			super::hint(ui, "每日滚动，保留最近 7 天。");
			super::hint(ui, &log_dir.display().to_string());

			super::section(ui, "关于");

			super::field_ui(ui, "版本", |ui| {
				ui.label(format!("v{}", daisy_core::APP_VERSION));
			});

			// 更新状态 + 对应操作：同一时刻只给一个主操作，
			// 其余阶段显示进度文字或只读说明
			match update {
				UpdateView::Idle => {
					super::field_ui(ui, "更新", |ui| {
						check_update = design::outline_small_button(ui, "检查更新").clicked();
					});
					super::hint(
						ui,
						"通过 GitHub Release 检查并安装新版本；启动后也会在后台自动检查一次。",
					);
				},
				UpdateView::Checking => {
					super::field_ui(ui, "更新", |ui| {
						ui.spinner();
						ui.label("正在检查…");
					});
				},
				UpdateView::UpToDate => {
					super::field_ui(ui, "更新", |ui| {
						check_update = design::outline_small_button(ui, "重新检查").clicked();
						ui.label("已是最新版本");
					});
				},
				UpdateView::Available { version, notes } => {
					super::field_ui(ui, "更新", |ui| {
						download_update = design::outline_small_button(ui, "下载更新").clicked();
						ui.label(format!("发现新版本 v{version}"));
					});
					if !notes.is_empty() {
						super::hint(ui, &release_notes_excerpt(notes));
					}
					super::hint(
						ui,
						"下载完成后按 release 提供的 sha256 校验；装不装、何时重启由你决定。",
					);
				},
				UpdateView::Downloading {
					version,
					done,
					total,
				} => {
					super::field_ui(ui, "更新", |ui| {
						ui.spinner();
						ui.label(format!(
							"正在下载 v{version}… {}",
							crate::update::progress_text(*done, *total)
						));
					});
				},
				UpdateView::Ready { version } => {
					super::field_ui(ui, "更新", |ui| {
						install_update = design::filled_button(ui, "重启并更新").clicked();
						ui.label(format!("v{version} 已下载并校验"));
					});
					super::hint(
						ui,
						"会关闭当前窗口并重新打开新版本；进行中的终端 / RDP 会话会被断开。",
					);
				},
				UpdateView::Installing => {
					super::field_ui(ui, "更新", |ui| {
						ui.spinner();
						ui.label("正在替换程序文件…");
					});
				},
				UpdateView::Failed { message } => {
					super::field_ui(ui, "更新", |ui| {
						check_update = design::outline_small_button(ui, "重新检查").clicked();
						ui.label("更新失败");
					});
					super::hint(ui, message);
				},
			}
		});
	});

	if open_log_dir {
		return SettingsOutcome::OpenLogDir;
	}
	if check_update {
		return SettingsOutcome::CheckUpdate;
	}
	if download_update {
		return SettingsOutcome::DownloadUpdate;
	}
	if install_update {
		return SettingsOutcome::InstallUpdate;
	}
	if open {
		SettingsOutcome::Open
	} else {
		SettingsOutcome::Closed
	}
}

/// 主题偏好展示名。
fn theme_label(theme: Theme) -> &'static str {
	match theme {
		Theme::System => "跟随系统",
		Theme::Light => "浅色",
		Theme::Dark => "深色",
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 字体列表里的行不许被压扁或互相叠上。
	///
	/// 起因：曾经在 `ComboBox::show_ui` 里调 `ui.set_max_height(360)`，把
	/// 下拉内部 `ScrollArea` 的高度预算搞乱，最后几行挤在一起、文字压在下一行上。
	/// 现在高度只交给 `ComboBox::height()`，这个用例守住「行与行不重叠」。
	#[test]
	fn font_rows_keep_their_height() {
		let ctx = egui::Context::default();
		crate::fonts::install_fonts(&ctx, None, None);

		let mut rows: Vec<(f32, f32)> = Vec::new();
		let mut output = ctx.run_ui(
			egui::RawInput {
				screen_rect: Some(egui::Rect::from_min_size(
					egui::Pos2::ZERO,
					egui::vec2(240.0, 400.0),
				)),
				..Default::default()
			},
			|ui| {
				ui.spacing_mut().item_spacing.y = 2.0;
				for index in 0..6 {
					let before = ui.cursor().min.y;
					let clicked = font_row(ui, "Menlo", index % 2 == 0, index == 0);
					rows.push((before, ui.cursor().min.y));
					// 没点击就不该返回 true（否则下拉会莫名其妙自己关掉）
					assert!(!clicked);
				}
			},
		);
		output.textures_delta.clear();

		for (before, after) in &rows {
			assert!(after - before >= 21.5, "行高被压扁了：{before} → {after}");
		}
		for pair in rows.windows(2) {
			assert!(
				pair[1].0 >= pair[0].1 - 0.01,
				"下一行压在了上一行上：{:?} 之后接 {:?}",
				pair[0],
				pair[1]
			);
		}
	}
}
