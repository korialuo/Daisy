//! SSH 隧道弹窗：新建本地端口转发、查看与停止当前会话已有的隧道。
//!
//! 视图只做输入收集与校验，真正的监听/转发由应用层在 `daisy-ssh` 上启动。

use std::time::Duration;

use daisy_ssh::LocalForwardSpec;

use crate::design;
use crate::ssh_tunnel::TunnelInfo;

/// 弹窗尺寸。
const DIALOG_SIZE: [f32; 2] = [480.0, 430.0];

/// 隧道列表滚动区最大高度。
const LIST_MAX_HEIGHT: f32 = 120.0;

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

/// 画 SSH 隧道弹窗。
pub fn ui(
	ctx: &egui::Context,
	open: &mut bool,
	state: &mut TunnelDialogState,
	tunnels: &[TunnelInfo],
) -> Option<TunnelDialogAction> {
	let mut action = None;
	let mut cancel_clicked = false;
	super::dialog(ctx, "SSH 隧道", DIALOG_SIZE, open, |ui| {
		super::hint(
			ui,
			"使用当前 SSH 会话转发：本机只监听 127.0.0.1，远端地址由 SSH 服务器解析并连接。",
		);
		ui.add_space(4.0);
		super::field(ui, "本地端口", |ui| {
			super::text_row(
				ui,
				egui::TextEdit::singleline(&mut state.local_port).hint_text("留空或 0 = 自动分配"),
			)
		});
		super::field(ui, "远端地址", |ui| {
			super::text_row(
				ui,
				egui::TextEdit::singleline(&mut state.remote_host).hint_text("例如 127.0.0.1"),
			)
		});
		super::field(ui, "远端端口", |ui| {
			super::text_row(
				ui,
				egui::TextEdit::singleline(&mut state.remote_port).hint_text("例如 3306"),
			)
		});
		super::hint(ui, "本机程序连接 127.0.0.1:本地端口 即可到达远端目标。");

		if let Some(error) = &state.error {
			ui.add_space(4.0);
			ui.colored_label(ui.visuals().error_fg_color, error);
		}

		ui.add_space(8.0);
		ui.horizontal(|ui| {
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
		});

		super::divider(ui);

		let tokens = design::tokens(ui.ctx());
		ui.horizontal(|ui| {
			ui.add(egui::Label::new(egui::RichText::new("当前隧道").strong()).selectable(false));
			if !tunnels.is_empty() {
				design::caption(ui, format!("{} 条", tunnels.len()), tokens.text_muted);
			}
		});

		if tunnels.is_empty() {
			super::hint(ui, "当前 SSH 会话还没有隧道。");
		} else {
			egui::ScrollArea::vertical()
				.max_height(LIST_MAX_HEIGHT)
				.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
				.show(ui, |ui| {
					for (index, tunnel) in tunnels.iter().enumerate() {
						ui.allocate_ui_with_layout(
							egui::vec2(ui.available_width(), 26.0),
							egui::Layout::right_to_left(egui::Align::Center),
							|ui| {
								if design::ghost_button(ui, "停止").clicked() {
									action = Some(TunnelDialogAction::Stop(tunnel.id));
								}
								design::caption(
									ui,
									format!("（{}个连接）", tunnel.connections),
									tokens.text_muted,
								);
								design::caption(
									ui,
									format!(
										"{} → {}:{}",
										tunnel.local_addr, tunnel.remote_host, tunnel.remote_port
									),
									tokens.text_muted,
								);
								let label = format!("SSH 隧道{}", index + 1);
								ui.add(
									egui::Label::new(
										egui::RichText::new(label)
											.size(design::FONT_XS)
											.color(tokens.text),
									)
									.selectable(false),
								);
							},
						);
						ui.add_space(2.0);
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
}
