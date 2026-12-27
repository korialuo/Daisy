//! SSH 隧道弹窗：新建本地端口转发、查看与停止当前会话已有的隧道。
//!
//! 视图只做输入收集与校验，真正的监听/转发由应用层在 `daisy-ssh` 上启动。
//!
//! 布局收成两块卡片：上方是新建表单（本地端口 + 远端目标两行），
//! 下方是已有隧道列表（每行一张小卡片）。弹窗高度随内容变化，不留大片空白。

use std::time::Duration;

use daisy_ssh::LocalForwardSpec;

use crate::design;
use crate::ssh_tunnel::TunnelInfo;

/// 弹窗宽度。
const DIALOG_WIDTH: f32 = 460.0;

/// 表单标签列宽度。
const LABEL_WIDTH: f32 = 64.0;

/// 输入框统一高度。
const INPUT_HEIGHT: f32 = 28.0;

/// 隧道列表最多同时显示几行（更多时滚动）。
const LIST_MAX_ROWS: usize = 3;

/// 单条隧道行内容高度（不含卡片内边距）。
const TUNNEL_ROW_HEIGHT: f32 = 26.0;

/// 单条隧道卡片高度（内容 + 上下内边距 8×2）。
const TUNNEL_CARD_HEIGHT: f32 = TUNNEL_ROW_HEIGHT + 16.0;

/// 隧道卡片之间的间隔。
const TUNNEL_ROW_GAP: f32 = 8.0;

/// 空列表提示卡片高度。
const EMPTY_LIST_HEIGHT: f32 = 36.0;

/// 弹窗表单状态。
#[derive(Debug, Clone)]
pub struct TunnelDialogState {
	/// 本地端口输入；留空或 `0` 表示自动分配。
	pub local_port: String,
	/// 远端目标地址；默认 `127.0.0.1`。
	pub remote_host: String,
	/// 远端目标端口。
	pub remote_port: String,
	/// 上一次提交/绑定的错误，供弹窗内展示。
	pub error: Option<String>,
}

impl Default for TunnelDialogState {
	fn default() -> Self {
		Self {
			local_port: String::new(),
			remote_host: "127.0.0.1".to_string(),
			remote_port: String::new(),
			error: None,
		}
	}
}

impl TunnelDialogState {
	/// 全新表单（远端地址预填 `127.0.0.1`）。
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// 校验输入并生成转发规格；错误文案可直接显示在弹窗里。
	pub fn build_spec(&self) -> Result<LocalForwardSpec, String> {
		let local_port = parse_port(&self.local_port, true, "本地端口")?;
		let remote_host = self.remote_host.trim();
		if remote_host.is_empty() {
			return Err("请填写远端地址".to_string());
		}
		if remote_host
			.chars()
			.any(|ch| ch.is_whitespace() || ch.is_control())
		{
			return Err("远端地址不能包含空白或控制字符".to_string());
		}
		let remote_port = parse_port(&self.remote_port, false, "远端端口")?;
		Ok(LocalForwardSpec::new(local_port, remote_host, remote_port))
	}
}

/// 解析端口输入；`allow_zero` 为真时空输入/`0` 表示自动分配。
fn parse_port(text: &str, allow_zero: bool, label: &str) -> Result<u16, String> {
	let text = text.trim();
	if text.is_empty() {
		if allow_zero {
			return Ok(0);
		}
		return Err(format!("请填写{label}"));
	}
	let port: u32 = text
		.parse()
		.map_err(|_| format!("{label}需为数字：{text}"))?;
	if port > u32::from(u16::MAX) {
		return Err(format!("{label}需在 0-65535 之间"));
	}
	if !allow_zero && port == 0 {
		return Err(format!("{label}需在 1-65535 之间"));
	}
	Ok(port as u16)
}

/// 弹窗本帧产生的动作。
pub enum TunnelDialogAction {
	/// 新建一条隧道。
	Create(LocalForwardSpec),
	/// 停止指定隧道。
	Stop(u64),
}

/// 列表区域高度（最多同时显示 3 行，更多时在内部滚动）。
fn list_height(tunnel_count: usize) -> f32 {
	if tunnel_count == 0 {
		EMPTY_LIST_HEIGHT
	} else {
		let rows = tunnel_count.min(LIST_MAX_ROWS) as f32;
		rows * TUNNEL_CARD_HEIGHT + (rows - 1.0).max(0.0) * TUNNEL_ROW_GAP
	}
}

/// 按内容计算弹窗高度，避免固定高度留下大片空白或裁掉内容。
///
/// 头部 52 是自绘标题栏 + 分隔线 + 间距的保守估计；其余按常量逐项相加，
/// 末尾再留 8 的余量。宁可多几像素空白，也不要裁到内容。
fn dialog_height(tunnel_count: usize, has_error: bool) -> f32 {
	let error_height = if has_error { 8.0 + 18.0 } else { 0.0 };
	52.0 // 标题栏 + 分隔线
		+ 16.0 // 顶部说明文字
		+ 10.0 // 说明 → 表单
		+ (88.0 + error_height) // 表单卡片
		+ 10.0 // 表单 → 按钮
		+ 28.0 // 按钮行
		+ 14.0 // 按钮 → 列表标题
		+ 18.0 // 列表标题
		+ 8.0 // 标题 → 列表
		+ list_height(tunnel_count)
		+ 10.0 // 内容底部内边距
		+ 8.0 // 安全余量
}

/// 画一个统一高度的输入框。
fn field_input(ui: &mut egui::Ui, width: f32, edit: egui::TextEdit<'_>) -> egui::Response {
	ui.add_sized(
		[width, INPUT_HEIGHT],
		edit.vertical_align(egui::Align::Center)
			.margin(egui::Margin {
				left: 10,
				right: 10,
				top: 2,
				bottom: 2,
			}),
	)
}

/// 表单左侧的固定宽度标签。
fn row_label(ui: &mut egui::Ui, text: &str, tokens: &design::Tokens) {
	ui.allocate_ui_with_layout(
		egui::vec2(LABEL_WIDTH, INPUT_HEIGHT),
		egui::Layout::left_to_right(egui::Align::Center),
		|ui| {
			ui.add(
				egui::Label::new(
					egui::RichText::new(text)
						.size(design::FONT_BASE)
						.color(tokens.text_dim),
				)
				.selectable(false),
			);
		},
	);
}

/// 画 SSH 隧道弹窗。
pub fn ui(
	ctx: &egui::Context,
	open: &mut bool,
	state: &mut TunnelDialogState,
	tunnels: &[TunnelInfo],
) -> Option<TunnelDialogAction> {
	let mut action = None;
	let mut cancel_clicked = false;

	let size = [
		DIALOG_WIDTH,
		dialog_height(tunnels.len(), state.error.is_some()),
	];
	super::dialog(ctx, "SSH 隧道", size, open, |ui| {
		let tokens = design::tokens(ui.ctx());
		// 内容区全部用显式间距，高度才能按常量算准。
		ui.spacing_mut().item_spacing.y = 0.0;

		ui.add(
			egui::Label::new(
				egui::RichText::new("本机监听 127.0.0.1，经当前 SSH 会话转发到远端目标")
					.size(design::FONT_XS)
					.color(tokens.text_muted),
			)
			.selectable(false),
		);
		ui.add_space(10.0);

		// ---- 新建表单卡片 ----
		egui::Frame::NONE
			.fill(tokens.bg_base)
			.stroke(egui::Stroke::new(0.5, tokens.border_soft))
			.corner_radius(design::RADIUS_LG as f32)
			.inner_margin(egui::Margin::symmetric(12, 12))
			.show(ui, |ui| {
				ui.spacing_mut().item_spacing.y = 0.0;

				ui.horizontal(|ui| {
					ui.spacing_mut().item_spacing.x = 0.0;
					row_label(ui, "本地端口", &tokens);
					ui.add_space(10.0);
					field_input(
						ui,
						96.0,
						egui::TextEdit::singleline(&mut state.local_port).hint_text("自动"),
					);
					ui.add_space(8.0);
					ui.add(
						egui::Label::new(
							egui::RichText::new("留空自动分配")
								.size(design::FONT_XS)
								.color(tokens.text_faint),
						)
						.selectable(false),
					);
				});
				ui.add_space(8.0);
				ui.horizontal(|ui| {
					ui.spacing_mut().item_spacing.x = 0.0;
					row_label(ui, "远端目标", &tokens);
					ui.add_space(10.0);
					field_input(
						ui,
						246.0,
						egui::TextEdit::singleline(&mut state.remote_host).hint_text("127.0.0.1"),
					);
					ui.add_space(6.0);
					ui.add(
						egui::Label::new(
							egui::RichText::new(":")
								.size(design::FONT_BASE)
								.color(tokens.text_muted),
						)
						.selectable(false),
					);
					ui.add_space(6.0);
					field_input(
						ui,
						64.0,
						egui::TextEdit::singleline(&mut state.remote_port).hint_text("443"),
					);
				});

				if let Some(error) = &state.error {
					ui.add_space(8.0);
					ui.add(
						egui::Label::new(
							egui::RichText::new(error)
								.size(design::FONT_XS)
								.color(tokens.danger),
						)
						.wrap()
						.selectable(false),
					);
				}
			});

		ui.add_space(10.0);
		// 显式指定行高：在竖向布局里直接 `with_layout` 会把整段剩余高度吃掉。
		ui.allocate_ui_with_layout(
			egui::vec2(ui.available_width(), 28.0),
			egui::Layout::right_to_left(egui::Align::Center),
			|ui| {
				ui.spacing_mut().item_spacing.x = 8.0;
				if design::filled_button(ui, "新建隧道").clicked() {
					match state.build_spec() {
						Ok(spec) => action = Some(TunnelDialogAction::Create(spec)),
						Err(error) => state.error = Some(error),
					}
				}
				if design::ghost_button(ui, "取消").clicked() {
					cancel_clicked = true;
				}
			},
		);

		ui.add_space(14.0);
		ui.horizontal(|ui| {
			ui.spacing_mut().item_spacing.x = 6.0;
			ui.add(
				egui::Label::new(
					egui::RichText::new("已有隧道")
						.size(design::FONT_BASE)
						.color(tokens.text)
						.strong(),
				)
				.selectable(false),
			);
			if !tunnels.is_empty() {
				design::caption(ui, format!("{} 条", tunnels.len()), tokens.text_muted);
			}
		});
		ui.add_space(8.0);

		if tunnels.is_empty() {
			egui::Frame::NONE
				.fill(tokens.bg_base)
				.stroke(egui::Stroke::new(0.5, tokens.border_soft))
				.corner_radius(design::RADIUS_LG as f32)
				.inner_margin(egui::Margin::symmetric(12, 10))
				.show(ui, |ui| {
					ui.add(
						egui::Label::new(
							egui::RichText::new("还没有隧道，填写上方表单即可新建")
								.size(design::FONT_XS)
								.color(tokens.text_faint),
						)
						.selectable(false),
					);
				});
		} else {
			egui::ScrollArea::vertical()
				.max_height(list_height(tunnels.len()))
				.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
				.show(ui, |ui| {
					ui.spacing_mut().item_spacing.y = TUNNEL_ROW_GAP;
					for (index, tunnel) in tunnels.iter().enumerate() {
						egui::Frame::NONE
							.fill(tokens.bg_base)
							.stroke(egui::Stroke::new(0.5, tokens.border_soft))
							.corner_radius(design::RADIUS_LG as f32)
							.inner_margin(egui::Margin::symmetric(12, 8))
							.show(ui, |ui| {
								let badge_text = format!("{} 个连接", tunnel.connections);
								let badge_font = egui::FontId::proportional(design::FONT_XS);
								let badge_text_width = ui
									.painter()
									.layout_no_wrap(badge_text.clone(), badge_font, tokens.text)
									.size()
									.x;
								let badge_width = badge_text_width + 14.0;
								let stop_width = 46.0;
								let row_gap = 8.0;
								let left_width = (ui.available_width()
									- badge_width - stop_width - row_gap * 2.0
									- 6.0)
									.max(120.0);

								ui.horizontal(|ui| {
									ui.spacing_mut().item_spacing.x = 0.0;
									ui.allocate_ui_with_layout(
										egui::vec2(left_width, TUNNEL_ROW_HEIGHT),
										egui::Layout::left_to_right(egui::Align::Center),
										|ui| {
											ui.spacing_mut().item_spacing.x = 0.0;
											ui.add(
												egui::Label::new(
													egui::RichText::new(format!(
														"SSH 隧道{}",
														index + 1
													))
													.size(design::FONT_BASE)
													.color(tokens.text),
												)
												.selectable(false),
											);
											ui.add_space(8.0);
											ui.add(
												egui::Label::new(
													egui::RichText::new(format!(
														"{} → {}:{}",
														tunnel.local_addr,
														tunnel.remote_host,
														tunnel.remote_port
													))
													.size(design::FONT_XS)
													.color(tokens.text_muted),
												)
												.truncate()
												.selectable(false),
											);
										},
									);
									ui.with_layout(
										egui::Layout::right_to_left(egui::Align::Center),
										|ui| {
											ui.spacing_mut().item_spacing.x = row_gap;
											if design::ghost_button(ui, "停止").clicked() {
												action = Some(TunnelDialogAction::Stop(tunnel.id));
											}
											let (badge_fill, badge_text_color) =
												if tunnel.connections > 0 {
													(tokens.accent_fill, tokens.accent_text)
												} else {
													(tokens.bg_raised, tokens.text_muted)
												};
											egui::Frame::NONE
												.fill(badge_fill)
												.corner_radius(design::RADIUS_SM as f32)
												.inner_margin(egui::Margin::symmetric(7, 2))
												.show(ui, |ui| {
													ui.add(
														egui::Label::new(
															egui::RichText::new(badge_text)
																.size(design::FONT_XS)
																.color(badge_text_color),
														)
														.selectable(false),
													);
												});
										},
									);
								});
							});
					}
				});
		}

		// 连接数在后台线程里变化，定时重绘刷新
		ctx.request_repaint_after(Duration::from_millis(500));
	});
	if cancel_clicked {
		*open = false;
	}
	action
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn builds_spec_with_auto_local_port() {
		let state = TunnelDialogState {
			local_port: String::new(),
			remote_host: " 127.0.0.1 ".to_string(),
			remote_port: " 3306 ".to_string(),
			error: None,
		};
		let spec = state.build_spec().expect("应通过校验");
		assert_eq!(spec.local_port, 0, "留空表示自动分配");
		assert_eq!(spec.remote_host, "127.0.0.1");
		assert_eq!(spec.remote_port, 3306);
	}

	#[test]
	fn rejects_missing_or_invalid_ports() {
		let mut state = TunnelDialogState {
			remote_port: String::new(),
			..TunnelDialogState::default()
		};
		assert!(state.build_spec().unwrap_err().contains("请填写远端端口"));

		state.remote_port = "0".to_string();
		assert!(state.build_spec().is_err(), "远端端口 0 应被拒绝");

		state.remote_port = "70000".to_string();
		assert!(state.build_spec().is_err(), "超出范围的端口应被拒绝");

		state.remote_port = "3306".to_string();
		state.local_port = "abc".to_string();
		assert!(state.build_spec().unwrap_err().contains("本地端口"));

		state.local_port = "13306".to_string();
		assert_eq!(state.build_spec().expect("应通过").local_port, 13306);

		state.remote_host = " ".to_string();
		assert!(state.build_spec().is_err(), "空远端地址应被拒绝");
	}

	#[test]
	fn dialog_height_grows_with_tunnels_but_caps_list() {
		assert!(dialog_height(0, false) < dialog_height(1, false));
		assert!(dialog_height(1, false) < dialog_height(2, false));
		assert_eq!(
			dialog_height(3, false),
			dialog_height(9, false),
			"超过 3 条后列表滚动，弹窗不再增高"
		);
		assert!(dialog_height(0, true) > dialog_height(0, false));
	}
}
