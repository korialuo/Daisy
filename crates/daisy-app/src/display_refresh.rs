//! 显示器刷新率探测：画面轮询/光标重绘节奏跟着屏幕走。
//!
//! 之前 RDP 视图把重绘间隔写死成 16ms（约 60fps）：在 120Hz 的 ProMotion
//! 屏或高刷外接屏上，本地绘制的光标和远端画面都被压在 60fps，观感比本机
//! 光标发涩。这里查询主显示器刷新率，换算成一帧的间隔。
//!
//! 平台差异收敛在这个模块里（macOS 走 AppKit，Windows 走 GDI）；探测失败
//! 一律回落到 60Hz，不让探测本身影响功能。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 探测失败时的刷新率。
const FALLBACK_HZ: u32 = 60;
/// 夹取范围。下限取 60 而不是 30：Windows 的 RDP 虚拟显示会报 32Hz 这类
/// 低值，若照单全收反而把刷新节奏拖到 31ms（比旧的 16ms 还慢）；真实显示器
/// 至少 60Hz，低于 60 一律按 60 结算。上限防止探测值异常烧 CPU。
const MIN_HZ: u32 = 60;
const MAX_HZ: u32 = 240;

/// 软件光栅化时的帧间隔下限（20fps）。
///
/// 虚拟机（尤其没有 3D 加速的 Windows ARM64）里 wgpu 拿不到硬件适配器，
/// 会落到 WARP 软件光栅化——每重绘一帧都是整窗在 CPU 上重新栅格化。
/// 不设上限的话，远端画面一来就按显示器刷新率（60-240fps）持续重绘，
/// 4 核也能烧到 80-90%。20fps 对远端桌面操作够用，CPU 占用能降一个量级。
const SOFTWARE_MIN_INTERVAL: Duration = Duration::from_millis(50);

/// 当前渲染器是否为软件光栅化（由启动时探测到的 wgpu 适配器决定）。
static SOFTWARE_RENDERER: AtomicBool = AtomicBool::new(false);

/// 标记渲染器是否为软件光栅化。
pub fn set_software_renderer(software: bool) {
	SOFTWARE_RENDERER.store(software, Ordering::Relaxed);
}

/// 渲染器是否为软件光栅化。
#[must_use]
pub fn is_software_renderer() -> bool {
	SOFTWARE_RENDERER.load(Ordering::Relaxed)
}

/// 软件光栅化下调低后的帧率上限（fps）——仅用于日志展示。
#[must_use]
pub fn software_fps_cap() -> u32 {
	u32::try_from(1000 / SOFTWARE_MIN_INTERVAL.as_millis()).unwrap_or(20)
}

/// 适配器名字看起来像软件光栅化（WARP / SwiftShader / llvmpipe）。
///
/// `DeviceType::Cpu` 是主判据；名字兜底那些报成 `Other` 的虚拟显卡软件实现。
#[must_use]
pub fn is_software_adapter_name(name: &str) -> bool {
	let lower = name.to_ascii_lowercase();
	[
		"microsoft basic render",
		"microsoft basic display",
		"swiftshader",
		"llvmpipe",
		"softpipe",
		"warp",
	]
	.iter()
	.any(|needle| lower.contains(needle))
}

/// 把刷新率换算成一帧的间隔（夹进合理范围）。
#[must_use]
pub fn frame_interval_for(refresh_hz: u32) -> Duration {
	let hz = refresh_hz.clamp(MIN_HZ, MAX_HZ);
	Duration::from_secs_f64(1.0 / f64::from(hz))
}

/// 当前主显示器刷新率（Hz），进程内缓存一次。
#[must_use]
pub fn refresh_hz() -> u32 {
	static CACHED: OnceLock<u32> = OnceLock::new();
	*CACHED.get_or_init(|| {
		query_refresh_hz()
			.unwrap_or(FALLBACK_HZ)
			.clamp(MIN_HZ, MAX_HZ)
	})
}

/// 一帧的目标间隔。首次调用时记一条日志，方便真机确认探测值。
///
/// 软件光栅化时把间隔下限抬到 [`SOFTWARE_MIN_INTERVAL`]（20fps）：探测定在
/// 启动早期、适配器信息在创建窗口后才拿到，所以这里不缓存结果、每次按当前
/// 标志现算，软件渲染的降档才能立刻生效。
#[must_use]
pub fn frame_interval() -> Duration {
	static LOGGED: OnceLock<()> = OnceLock::new();
	let hz = refresh_hz();
	let base = frame_interval_for(hz);
	let interval = if is_software_renderer() {
		base.max(SOFTWARE_MIN_INTERVAL)
	} else {
		base
	};
	LOGGED.get_or_init(|| {
		tracing::info!("[显示] 主显示器刷新率 {hz}Hz，帧/重绘间隔 {base:?}");
	});
	interval
}

#[cfg(target_os = "macos")]
fn query_refresh_hz() -> Option<u32> {
	use objc2::runtime::{AnyObject, Bool};
	use objc2::{class, msg_send, sel};

	// SAFETY: 只读查询 AppKit 的 `NSScreen`；主线程/任意线程调用均安全。
	unsafe {
		let screen: *mut AnyObject = msg_send![class!(NSScreen), mainScreen];
		if screen.is_null() {
			return None;
		}
		// `maximumFramesPerSecond` 需要 macOS 12+；老系统按「不知道」处理。
		let responds: Bool = msg_send![screen, respondsToSelector: sel!(maximumFramesPerSecond)];
		if !responds.as_bool() {
			return None;
		}
		let fps: isize = msg_send![screen, maximumFramesPerSecond];
		u32::try_from(fps).ok().filter(|hz| *hz >= MIN_HZ)
	}
}

#[cfg(target_os = "windows")]
fn query_refresh_hz() -> Option<u32> {
	use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, VREFRESH};

	// SAFETY: GetDC/ReleaseDC 成对调用；失败时 hdc 为空指针直接返回。
	unsafe {
		let hdc = GetDC(None);
		if hdc.0.is_null() {
			return None;
		}
		let hz = GetDeviceCaps(Some(hdc), VREFRESH);
		ReleaseDC(None, hdc);
		u32::try_from(hz).ok().filter(|hz| *hz >= MIN_HZ)
	}
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn query_refresh_hz() -> Option<u32> {
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn frame_interval_tracks_refresh_rate() {
		// 60Hz ≈ 16.67ms，120Hz ≈ 8.33ms
		let d60 = frame_interval_for(60).as_secs_f64();
		let d120 = frame_interval_for(120).as_secs_f64();
		assert!((d60 - 1.0 / 60.0).abs() < 1e-6, "60Hz 间隔不对：{d60}");
		assert!((d120 - 1.0 / 120.0).abs() < 1e-6, "120Hz 间隔不对：{d120}");
		assert!(d120 < d60, "高刷屏的间隔必须更短");
	}

	#[test]
	fn abnormal_refresh_rates_are_clamped() {
		assert_eq!(frame_interval_for(0), frame_interval_for(60));
		assert_eq!(frame_interval_for(1), frame_interval_for(60));
		// Windows RDP 虚拟显示会报 32Hz：不能照单全收把节奏拖慢
		assert_eq!(frame_interval_for(32), frame_interval_for(60));
		assert_eq!(frame_interval_for(10_000), frame_interval_for(MAX_HZ));
	}

	#[test]
	fn software_adapter_names_are_detected() {
		assert!(is_software_adapter_name("Microsoft Basic Render Driver"));
		assert!(is_software_adapter_name("llvmpipe (LLVM 17.0.6, 128 bits)"));
		assert!(is_software_adapter_name("SwiftShader Device"));
		assert!(!is_software_adapter_name("Apple M4"));
		assert!(!is_software_adapter_name(
			"Parallels Display Adapter (WDDM)"
		));
	}

	#[test]
	fn software_cap_is_slower_than_any_refresh_rate() {
		// 软件渲染的下限必须不低于最高刷新率对应间隔，否则高刷机上还会烧 CPU
		assert!(SOFTWARE_MIN_INTERVAL >= frame_interval_for(MAX_HZ));
		assert_eq!(software_fps_cap(), 20);
	}
}
