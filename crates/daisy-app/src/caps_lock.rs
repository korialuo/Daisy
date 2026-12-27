//! CapsLock 键的补漏：把「大小写切换」送到 RDP 远端。
//!
//! egui 0.36 的 `Key` 没有 CapsLock 变体，egui-winit 也不映射它，所以
//! 这个键到不了 `egui::Event::Key`。这里绕过 egui，直接在应用层捕获：
//!
//! - **macOS**：winit 0.30 的 `flagsChanged:` 只处理 Shift / Ctrl / Alt /
//!   Super，CapsLock 连 `KeyboardInput` 都不产生。装一个 `NSEvent` 本地监听
//!   捕捉 CapsLock 的状态切换，并主动请求重绘。
//! - **Windows**：winit 会产出 `KeyboardInput`（随后被 egui-winit 丢掉），
//!   但界面仍会重绘一帧；每帧在 `logic` 里读 `GetKeyState(VK_CAPITAL)` 的
//!   低位，和上一帧比较有没有变化。只在应用持续聚焦期间比较：失焦期间
//!   在别的程序里切的状态只用来对齐基准，不会回到 Daisy 时补发。
//!
//! 两条路都只记「待转发次数」，由 RDP 视图在确认焦点与活动窗口后把 CapsLock
//! 按下/抬起发给远端；带时间戳防止焦点在本地输入框时按下的切换迟到误发。

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 待转发标记的有效期。RDP 视图下一帧就会消费；超过这个时间说明当时
/// 画布没有焦点，按下的这一下不该再补发给远端。
const PENDING_MAX_AGE: Duration = Duration::from_millis(300);

/// 最近一段时间内积攒的 CapsLock 切换。用计数而不是布尔：同一帧里连按两下
/// 是「切两次」（等于没切），不能压成一次。
struct Pending {
	count: usize,
	latest: Option<Instant>,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending {
	count: 0,
	latest: None,
});

/// 安装平台相关的 CapsLock 监听（只应在主线程调用一次）。
pub fn install(ctx: &egui::Context) {
	#[cfg(target_os = "macos")]
	mac::install(ctx);
	#[cfg(not(target_os = "macos"))]
	let _ = ctx;
}

/// 每帧同步一次本机 CapsLock 状态。
///
/// macOS：对齐监听器的「上一次状态」基准，免得失焦期间在别处切过状态后
/// 下一次按键被判成没有变化。
/// Windows：轮询状态变化并记待转发次数。
pub fn sync_state(ctx: &egui::Context) {
	#[cfg(target_os = "macos")]
	{
		let _ = ctx;
		mac::sync_state();
	}
	#[cfg(target_os = "windows")]
	win::poll(ctx);
	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	let _ = ctx;
}

/// 取走待转发的 CapsLock 切换次数。
///
/// 过期（超过 [`PENDING_MAX_AGE`]）的标记直接丢弃并返回 `0`。
pub fn take_toggles() -> usize {
	let mut guard = PENDING.lock().unwrap_or_else(|error| error.into_inner());
	take_fresh(&mut guard, Instant::now())
}

/// 纯逻辑版的取走：方便单测时间过期行为，不碰全局锁。
fn take_fresh(pending: &mut Pending, now: Instant) -> usize {
	let count = pending.count;
	let fresh = pending
		.latest
		.is_some_and(|at| now.saturating_duration_since(at) <= PENDING_MAX_AGE);
	pending.count = 0;
	pending.latest = None;
	if fresh { count } else { 0 }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn mark_pending() {
	let mut guard = PENDING.lock().unwrap_or_else(|error| error.into_inner());
	guard.count = guard.count.saturating_add(1);
	guard.latest = Some(Instant::now());
}

/// Windows 轮询的跨帧状态。
///
/// 拆成独立的纯结构是为了能在任何宿主上用单测钉住「失焦切换不算、
/// 刚获得焦点只对齐基准」这些边界。
#[cfg(any(target_os = "windows", test))]
#[derive(Default)]
struct PollState {
	baseline: bool,
	has_baseline: bool,
	was_focused: bool,
}

/// 喂进一帧的采样，返回这一帧是否检测到一次「应用持续聚焦期间」的切换。
#[cfg(any(target_os = "windows", test))]
fn poll_step(state: &mut PollState, caps: bool, focused: bool) -> bool {
	let changed = focused && state.was_focused && state.has_baseline && caps != state.baseline;
	state.baseline = caps;
	state.has_baseline = true;
	state.was_focused = focused;
	changed
}

#[cfg(target_os = "windows")]
mod win {
	use std::sync::Mutex;

	use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL};

	use super::{PollState, mark_pending, poll_step};

	static STATE: Mutex<PollState> = Mutex::new(PollState {
		baseline: false,
		has_baseline: false,
		was_focused: false,
	});

	/// `VK_CAPITAL` 的低位是大小写锁定状态（高电平表示 CapsLock 开着）。
	fn current_caps() -> bool {
		// SAFETY: GetKeyState 只读取当前线程消息队列对应的按键状态，无副作用；
		// 在界面主线程（已有消息循环）调用。
		(unsafe { GetKeyState(VK_CAPITAL as i32) } & 1) != 0
	}

	pub(super) fn poll(ctx: &egui::Context) {
		let focused = ctx.input(|input| input.focused);
		let caps = current_caps();
		let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
		if poll_step(&mut state, caps, focused) {
			mark_pending();
		}
	}
}

#[cfg(target_os = "macos")]
mod mac {
	use std::ptr::NonNull;
	use std::sync::atomic::{AtomicBool, Ordering};

	use block2::RcBlock;
	use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags};

	use super::mark_pending;

	/// `kVK_CapsLock`：CapsLock 的虚拟键码（Apple QA1519）。
	const CAPS_LOCK_KEY_CODE: u16 = 0x39;

	/// 上一次看到的 CapsLock 状态。`flagsChanged:` 在按下和抬起时都可能来，
	/// 只比较标志位有没有**变化**，保证一次切换只记一次。
	static LAST_CAPS: AtomicBool = AtomicBool::new(false);

	fn caps_from_flags(flags: NSEventModifierFlags) -> bool {
		flags.contains(NSEventModifierFlags::CapsLock)
	}

	pub(super) fn sync_state() {
		let caps = caps_from_flags(NSEvent::modifierFlags_class());
		LAST_CAPS.store(caps, Ordering::Relaxed);
	}

	pub(super) fn install(ctx: &egui::Context) {
		sync_state();
		let ctx = ctx.clone();
		let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
			// SAFETY: AppKit 传入的是当前事件的有效对象，回调期间一直存活。
			let event_ref = unsafe { event.as_ref() };
			if event_ref.keyCode() == CAPS_LOCK_KEY_CODE {
				let caps = caps_from_flags(event_ref.modifierFlags());
				if LAST_CAPS.swap(caps, Ordering::Relaxed) != caps {
					mark_pending();
					// winit 不会因为这个事件触发重绘；主动叫醒界面，
					// 让 RDP 视图下一帧把切换转发出去。
					ctx.request_repaint();
				}
			}
			// 原样放行：本地 CapsLock 行为（输入法/本地输入框大小写）不能被拦。
			event.as_ptr()
		});
		// SAFETY: 掩码与 block 签名对应 NSEvent 的本地监听接口；
		// 回调原样返回事件指针（或 null 之外的合法事件），符合约定。
		let monitor = unsafe {
			NSEvent::addLocalMonitorForEventsMatchingMask_handler(
				NSEventMask::FlagsChanged,
				&handler,
			)
		};
		if let Some(monitor) = monitor {
			// 监听对象与 block 必须活到不再需要监听为止；本应用只需要这一只，
			// 且监听覆盖整个进程生命周期，直接泄漏即可。
			std::mem::forget(monitor);
			std::mem::forget(handler);
			tracing::info!("[输入] 已安装 macOS CapsLock 本地监听");
		} else {
			tracing::warn!("[输入] macOS CapsLock 本地监听安装失败");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fresh_toggle_is_taken_once() {
		let now = Instant::now();
		let mut pending = Pending {
			count: 1,
			latest: Some(now),
		};
		assert_eq!(take_fresh(&mut pending, now + Duration::from_millis(50)), 1);
		assert_eq!(pending.count, 0);
		assert_eq!(take_fresh(&mut pending, now + Duration::from_millis(60)), 0);
	}

	#[test]
	fn multiple_toggles_are_not_collapsed_into_one() {
		let now = Instant::now();
		let mut pending = Pending {
			count: 2,
			latest: Some(now),
		};
		assert_eq!(take_fresh(&mut pending, now + Duration::from_millis(50)), 2);
	}

	#[test]
	fn stale_toggle_is_dropped() {
		let now = Instant::now();
		let mut pending = Pending {
			count: 1,
			latest: Some(now),
		};
		assert_eq!(
			take_fresh(
				&mut pending,
				now + PENDING_MAX_AGE + Duration::from_millis(1)
			),
			0
		);
		assert_eq!(pending.count, 0, "过期标记也要清掉，不能留到下次误发");
	}

	#[test]
	fn empty_pending_is_zero() {
		let mut pending = Pending {
			count: 0,
			latest: None,
		};
		assert_eq!(take_fresh(&mut pending, Instant::now()), 0);
	}

	/// Windows 轮询：首次 / 失焦 / 刚获得焦点都只对齐基准，不能算切换。
	#[test]
	fn poll_aligns_baseline_when_unfocused_or_just_focused() {
		let mut state = PollState::default();
		assert!(!poll_step(&mut state, true, true), "首次采样只对齐基准");
		assert!(!poll_step(&mut state, false, false), "失焦时状态变化不算");
		assert!(!poll_step(&mut state, true, true), "刚获得焦点只对齐基准");
		assert!(
			poll_step(&mut state, false, true),
			"持续聚焦期间的净变化算一次切换"
		);
		assert!(!poll_step(&mut state, false, true), "同一状态不重复算");
	}
}
