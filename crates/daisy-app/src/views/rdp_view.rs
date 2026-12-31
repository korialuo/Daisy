//! RDP 画面视图：把帧上传成纹理、绘制到面板，并把键鼠输入转发给会话。
//!
//! 与终端视图并列，同属标签页内容（见 `session_mgr` 的 `TabContent`）。
//!
//! 缩放目前只有**适应窗口**一种；分辨率切换与铺满 / 原始大小 / 自定义比例
//! 属于步骤 64b。但**鼠标坐标反变换**这一步已经做了——没有它，点击位置
//! 会随窗口大小整体偏移，输入根本没法用。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use daisy_core::config::RdpShortcut;
use daisy_core::model::{MAX_SCALE_FACTOR, MIN_SCALE_FACTOR, ScaleMode, ScaleSettings};
use daisy_rdp::{
	ConnectionParams, FrameUpdate, InputEvent, Key as RdpKey, PointerButton as RdpPointerButton,
	WHEEL_DELTA, WheelAxis,
};

use crate::caps_lock;
use crate::design;
use crate::rdp_session::{RdpSession, RdpStatus};

/// 延迟渲染的按需读取源：持有剪贴板通道的 Arc，跨 COM 线程调 `read_chunk`
/// 同步等会话线程送字节。macOS 阶段尚未接入，故仅 Windows 编译。
#[cfg(target_os = "windows")]
struct ClipboardChunkSource {
	clipboard: std::sync::Arc<daisy_rdp::Clipboard>,
}

#[cfg(target_os = "windows")]
impl crate::deferred_clipboard_win::ChunkSource for ClipboardChunkSource {
	fn read(&self, index: u32, offset: u64, len: u32) -> Result<Vec<u8>, String> {
		self.clipboard.read_chunk(index, offset, len)
	}
}

/// 每个 [`RdpView`] 的唯一序号，用来生成视口 id。
///
/// **不能用标题或主机拼**：同一台主机可以开两个标签页，id 撞了会让两个
/// 独立窗口互相顶掉（egui 里同 id 的 viewport 只有一份）。
static NEXT_VIEW_ID: AtomicU64 = AtomicU64::new(1);

/// 无人值守验证：出图后自动把画面独立到单独窗口。
///
/// 独立窗口是新建的系统窗口，脚本化点击被系统权限拦（见 `MEMORY.md` 的
/// 无人值守一节），没有这个钩子就只能靠人点按钮才截得到那一幕。
/// 取值随意，存在即生效。
const SMOKE_DETACH_ENV: &str = "DAISY_SMOKE_RDP_DETACH";

/// 画面刷新时请求重绘的间隔。
///
/// 帧到达发生在 RDP 线程，UI 不主动重绘就收不到；本地绘制的远端光标也
/// 跟着这个节拍走。间隔跟随显示器刷新率（60Hz ≈ 16.7ms、120Hz ≈ 8.3ms），
/// 高刷屏不再被硬编码的 60fps 限死。
fn repaint_interval() -> Duration {
	crate::display_refresh::frame_interval()
}

/// 帧率统计窗口。
///
/// 取 1 秒：短了读数抖（RDP 的帧本来就一阵一阵地来），长了「拖窗口时掉帧」
/// 这种短时现象看不见。窗口结束时把帧数除以真实经过时长，所以窗口偶尔被
/// 拖长（切走标签页时不重绘）也不会算出离谱的数。
const FPS_WINDOW: Duration = Duration::from_millis(1000);

/// 滚轮 `Point` 单位下，一格对应的逻辑像素。
///
/// 触控板给的是连续像素位移，没有"格"的概念，只能取个步进值近似。
const POINTS_PER_WHEEL_NOTCH: f32 = 50.0;

/// 滚轮 `Page` 单位下一步算几格（极少出现，近似即可）。
const NOTCHES_PER_WHEEL_PAGE: f32 = 3.0;

/// 鼠标按键的槽位数（左 / 中 / 右）。
const BUTTON_SLOTS: usize = 3;

/// 「组合键」菜单的弹出宽度与最大高度。
const SHORTCUT_MENU_WIDTH: f32 = 240.0;
/// 「组合键」菜单下拉列表的最大高度。
const SHORTCUT_MENU_HEIGHT: f32 = 320.0;
/// 自定义组合键管理对话框里已有组合键列表的最大高度。
const SHORTCUT_LIST_HEIGHT: f32 = 120.0;

/// 四档缩放的按钮。顺序即工具栏上的排列顺序。
const SCALE_MODES: [(ScaleMode, &str); 4] = [
	(ScaleMode::Fit, "适应窗口"),
	(ScaleMode::Fill, "铺满"),
	(ScaleMode::Actual, "原始大小"),
	(ScaleMode::Custom, "自定义"),
];

/// 「跟随窗口」的目标分辨率（像素）= 可用区域（逻辑点）× `scale`。
///
/// - 自动 DPI 模式（本会话远端已按本机 DPI 缩放渲染）传 `pixels_per_point`：
///   Retina 上请求的就是窗口**物理像素**（1280×800 逻辑点 → 2560×1600）。
///   远端以 200% 渲染后返回 2560×1600 的帧，本机 `scale_geometry` 的
///   「适应窗口」把它贴进 1280×800 逻辑点 = 2560×1600 设备像素，逐像素 1:1，
///   文字与本地界面一样锐利（与 Stacio 的做法一致，2026-12-27 真机验证）。
/// - 兼容模式（远端不兑现 DPI 缩放，或普通屏）传 `1.0`：按逻辑点请求，
///   由本机放大铺满（旧行为 —— 字的大小对，但放大后略软）。
///
/// 结果夹在 disp 允许的范围内，并**向下取偶数**——奇数宽高在某些
/// 服务端上会算出一半像素的偏移，画面整体错半列。
fn follow_target(avail: egui::Vec2, scale: f32) -> (u32, u32) {
	let scale = if scale.is_finite() && scale > 0.0 {
		scale
	} else {
		1.0
	};
	let clamp = |value: f32| {
		let px = (value * scale).round().max(0.0) as u32;
		px.clamp(RESOLUTION_MIN, RESOLUTION_MAX) & !1
	};
	(clamp(avail.x), clamp(avail.y))
}

/// 判定「高像素密度屏」的像素密度阈值。
///
/// 实测（korialuo-dev，Win10 19044，2026-12-27）只有 100% 与 200% 两档可靠：
/// `150/140`（设备因子已合法）也不生效。macOS 的 backing scale 常规是
/// 1.0 / 2.0，叠加界面缩放后是 2.0×倍数的更大值；取 1.75 作阈值，只有
/// Retina 量级的屏才把远端 DPI 升到 200。
const HIDPI_PPP_THRESHOLD: f32 = 1.75;

/// 远端会话应使用的 DPI 缩放百分比（GCC `DesktopScaleFactor`）。
///
/// 只有「自动（适应本机 DPI）」且本机是高像素密度屏时才让远端按 200% 渲染；
/// 固定分辨率与兼容模式一律 100——保持原有行为，也避免给不兑现 DPI 缩放的
/// 旧版 Windows / Server 发一个它们会忽略（甚至导致 disp 请求失效）的值。
/// 远端 200% 是会话级属性（连接时经 GCC 确定，disp 布局改不了），所以切换
/// 到/离开自动 DPI 模式且期望值变化时，界面会自动重连一次。
fn desired_remote_dpi(follow: bool, compat: bool, pixels_per_point: f32) -> u32 {
	if follow && !compat && pixels_per_point.is_finite() && pixels_per_point >= HIDPI_PPP_THRESHOLD
	{
		200
	} else {
		100
	}
}

/// 「跟随窗口」目标的像素倍率：自动 DPI 会话（远端 200%）按本机像素密度
/// 请求物理像素；兼容模式 / 远端 100% 时按逻辑点（1.0）请求。
fn follow_scale(remote_dpi: u32, pixels_per_point: f32) -> f32 {
	if remote_dpi >= 150 && pixels_per_point.is_finite() && pixels_per_point > 0.0 {
		pixels_per_point
	} else {
		1.0
	}
}

/// 落库的 `Resolution` 是否属于「跟随窗口」（自动 DPI 或兼容模式）。
fn is_follow_resolution(resolution: daisy_core::model::Resolution) -> bool {
	matches!(
		resolution,
		daisy_core::model::Resolution::FitWindow
			| daisy_core::model::Resolution::FitWindowAt { .. }
			| daisy_core::model::Resolution::FitWindowCompat
			| daisy_core::model::Resolution::FitWindowCompatAt { .. }
	)
}

/// 落库的 `Resolution` 是否是「自动（兼容模式）」（逻辑点 + 本机放大）。
fn is_compat_resolution(resolution: daisy_core::model::Resolution) -> bool {
	matches!(
		resolution,
		daisy_core::model::Resolution::FitWindowCompat
			| daisy_core::model::Resolution::FitWindowCompatAt { .. }
	)
}

/// 把「界面想要的目标尺寸」换算成**发给远端的尺寸**。
///
/// 「放大」折算远端分辨率的模式（适应窗口 / 铺满）：150% 表示「远端渲染出来的
/// 东西在本机显示时放大 1.5 倍」，因此远端桌面要**缩小**到 1/1.5，绘制层再放大
/// 铺满画布。这是让字号真的变大、同时整屏仍可见的通道；100% 时原样返回。
/// 原始大小 / 自定义不调用这里的除法，见 [`remote_zoom_percent`]。
fn scaled_size(size: (u32, u32), scale_percent: u32) -> (u32, u32) {
	let scale = scale_percent.max(100) as f32 / 100.0;
	let convert = |value: u32| {
		let px = (value as f32 / scale).round() as u32;
		px.clamp(RESOLUTION_MIN, RESOLUTION_MAX) & !1
	};
	(convert(size.0), convert(size.1))
}

/// 「放大」是否折算成远端渲染分辨率。
///
/// - 适应窗口 / 铺满：画面要铺在窗口里，靠「远端按 1/倍数 渲染、本机放大铺满」
///   实现内容放大，像素尺寸由窗口决定。
/// - 原始大小 / 自定义：按像素基准显示，分辨率就是实际的远端分辨率；
///   放大只作用于本机绘制尺寸，否则 500% 时会把远端缩成 384×216，
///   画面反而和 100% 一样大（甚至更小）。
fn remote_zoom_percent(mode: ScaleMode, dpi: u32) -> u32 {
	match mode {
		ScaleMode::Fit | ScaleMode::Fill => dpi.max(100),
		ScaleMode::Actual | ScaleMode::Custom => 100,
	}
}

/// [`scaled_size`] 的逆运算：把远端实际尺寸还原成「界面上的目标尺寸」。
///
/// 用在「用远端真实尺寸校准工具栏」时——缩放 150% 时远端只有 733×530，
/// 直接显示它会让分辨率下拉看起来跟用户选的 1100×796 对不上。
fn unscaled_size(size: (u32, u32), scale_percent: u32) -> (u32, u32) {
	let scale = scale_percent.max(100) as f32 / 100.0;
	let convert = |value: u32| {
		let px = (value as f32 * scale).round() as u32;
		px.clamp(RESOLUTION_MIN, RESOLUTION_MAX) & !1
	};
	(convert(size.0), convert(size.1))
}

/// 整张贴图的 UV 区间。
fn full_uv() -> egui::Rect {
	egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0))
}

/// 把 `FrameUpdate::pixels`（预乘 RGBA，每像素一个小端 `u32`）零拷贝成
/// `egui::Color32` 数组。
///
/// 两边都是 4 字节、4 字节对齐，内存布局同为 `[R, G, B, A]`，且
/// `daisy-rdp` 保证 alpha 恒为 255（预乘后即原色）。`egui` 的
/// `ColorImage::from_rgba_unmultiplied` 会逐像素重算一次，debug 构建下
/// 1800×1382 要 ~90ms，是之前「不流畅」的最大单点；这里只搬指针。
fn color_pixels(pixels: Vec<u32>) -> Vec<egui::Color32> {
	const {
		assert!(std::mem::size_of::<egui::Color32>() == std::mem::size_of::<u32>());
		assert!(std::mem::align_of::<egui::Color32>() == std::mem::align_of::<u32>());
	}
	// SAFETY: 尺寸与对齐由上方 const 断言保证；Color32 是 [u8; 4] 的包裹，
	// 任意 4 字节都是合法值，且释放时全局分配器按同一布局回收。
	unsafe { std::mem::transmute::<Vec<u32>, Vec<egui::Color32>>(pixels) }
}

/// winit `CustomCursor::from_rgba` 允许的位图尺寸上限。
const CURSOR_MAX_SIZE: u16 = 2048;

/// winit 期望的光标位图尺寸单位是否需要乘 `pixels_per_point`。
///
/// egui-winit 把 `CustomCursorImage.size` / `hotspot` 原样传给
/// `winit::window::CustomCursor::from_rgba`，不做任何 DPI 换算；而 winit
/// 两个平台的单位**不一致**（实测 winit 0.30 源码）：
/// - macOS：`NSImage::initWithSize(width, height)` —— 位图按**逻辑点**摆放；
/// - Windows：`CreateIconIndirect` 直接用给的宽高建位图 —— **物理像素**。
///
/// 所以 Windows 上必须把逻辑点再乘 `pixels_per_point` 换成物理像素，
/// 否则高 DPI（自动 DPI 模式远端 200%、或系统 200% 缩放）下光标只有
/// 一半大（2026-12-29 真机：画面正常、鼠标光标很小）。
#[cfg(target_os = "windows")]
const CURSOR_SIZE_IS_PHYSICAL: bool = true;
#[cfg(not(target_os = "windows"))]
const CURSOR_SIZE_IS_PHYSICAL: bool = false;

/// 「远端桌面像素 → 光标位图尺寸」的换算比例。
///
/// 画面以 `image_rect`（逻辑点）显示 `frame`（远端像素）大小的桌面，
/// 光标位图要按同一比例缩放，否则自动 DPI（远端 200%）下大小不对：
/// 例如 2560×1600 的帧铺进 1280×800 逻辑点，比例 0.5，Windows 32×32 的
/// 光标占 16×16 逻辑点；Windows 上还要再乘 `pixels_per_point` 换成
/// 物理像素（见 [`CURSOR_SIZE_IS_PHYSICAL`]），Retina 上则是 16×16 逻辑点。
fn cursor_display_scale(
	image_rect: egui::Rect,
	frame: [u32; 2],
	pixels_per_point: f32,
) -> [f32; 2] {
	cursor_scale(
		image_rect.width(),
		image_rect.height(),
		frame,
		pixels_per_point,
		CURSOR_SIZE_IS_PHYSICAL,
	)
}

/// [`cursor_display_scale`] 的可测核心：显式传入「位图尺寸是否按物理像素」。
fn cursor_scale(
	displayed_width: f32,
	displayed_height: f32,
	frame: [u32; 2],
	pixels_per_point: f32,
	physical_size: bool,
) -> [f32; 2] {
	let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
		pixels_per_point
	} else {
		1.0
	};
	let platform = if physical_size { ppp } else { 1.0 };
	let axis = |displayed: f32, remote: u32| {
		if remote == 0 || !displayed.is_finite() || displayed <= 0.0 {
			1.0
		} else {
			(displayed / remote as f32 * platform).clamp(0.05, 16.0)
		}
	};
	[
		axis(displayed_width, frame[0]),
		axis(displayed_height, frame[1]),
	]
}

/// 把远端像素单位的光标重采样成逻辑点单位的 `CustomCursorImage`。
///
/// 用面积加权的箱式滤波（预乘 alpha 求平均再还原直通 RGBA）：缩小时薄线条
/// 不会因为抽点而消失或发黑，放大时也不会出现硬锯齿。
fn scaled_cursor_image(
	sprite: &daisy_rdp::CursorSprite,
	scale: [f32; 2],
) -> egui::CustomCursorImage {
	let convert_size = |value: u16, s: f32| -> u16 {
		((value as f32 * s).round() as u32).clamp(1, u32::from(CURSOR_MAX_SIZE)) as u16
	};
	let size = [
		convert_size(sprite.width, scale[0]),
		convert_size(sprite.height, scale[1]),
	];
	let clamp_hotspot = |value: u16, s: f32, limit: u16| -> u16 {
		((value as f32 * s).round() as u32).min(u32::from(limit) - 1) as u16
	};
	let hotspot = [
		clamp_hotspot(sprite.hot_x, scale[0], size[0]),
		clamp_hotspot(sprite.hot_y, scale[1], size[1]),
	];
	// 1:1 直接拷贝，不损失任何像素（普通屏 / 远端 100% 的常见情形）
	if size == [sprite.width, sprite.height] {
		return egui::CustomCursorImage {
			rgba: sprite.pixels.clone().into(),
			size,
			hotspot: [
				sprite.hot_x.min(sprite.width.saturating_sub(1)),
				sprite.hot_y.min(sprite.height.saturating_sub(1)),
			],
		};
	}
	let mut rgba = vec![0u8; usize::from(size[0]) * usize::from(size[1]) * 4];
	for dy in 0..usize::from(size[1]) {
		let sy0 = dy as f32 / scale[1];
		let sy1 = (dy + 1) as f32 / scale[1];
		let y_start = (sy0.floor() as i32).max(0);
		let y_end = (sy1.ceil() as i32).min(i32::from(sprite.height));
		for dx in 0..usize::from(size[0]) {
			let sx0 = dx as f32 / scale[0];
			let sx1 = (dx + 1) as f32 / scale[0];
			let x_start = (sx0.floor() as i32).max(0);
			let x_end = (sx1.ceil() as i32).min(i32::from(sprite.width));
			let mut sum = [0.0f32; 4];
			let mut weight_sum = 0.0f32;
			for sy in y_start..y_end {
				let wy = (sy1.min((sy + 1) as f32) - sy0.max(sy as f32)).max(0.0);
				for sx in x_start..x_end {
					let wx = (sx1.min((sx + 1) as f32) - sx0.max(sx as f32)).max(0.0);
					let weight = wx * wy;
					if weight <= 0.0 {
						continue;
					}
					let idx = (usize::try_from(sy).unwrap_or(0) * usize::from(sprite.width)
						+ usize::try_from(sx).unwrap_or(0))
						* 4;
					let Some(src) = sprite.pixels.get(idx..idx + 4) else {
						continue;
					};
					let alpha = f32::from(src[3]) / 255.0;
					sum[0] += f32::from(src[0]) * alpha * weight;
					sum[1] += f32::from(src[1]) * alpha * weight;
					sum[2] += f32::from(src[2]) * alpha * weight;
					sum[3] += f32::from(src[3]) * weight;
					weight_sum += weight;
				}
			}
			let out = (dy * usize::from(size[0]) + dx) * 4;
			if weight_sum <= 0.0 {
				continue;
			}
			let alpha = sum[3] / weight_sum;
			let rgb = if alpha > 0.001 {
				[sum[0], sum[1], sum[2]].map(|c| (c * 255.0 / sum[3]).clamp(0.0, 255.0))
			} else {
				[0.0; 3]
			};
			rgba[out] = rgb[0].round() as u8;
			rgba[out + 1] = rgb[1].round() as u8;
			rgba[out + 2] = rgb[2].round() as u8;
			rgba[out + 3] = alpha.round().clamp(0.0, 255.0) as u8;
		}
	}
	egui::CustomCursorImage {
		rgba: rgba.into(),
		size,
		hotspot,
	}
}

/// 远端分辨率预设（S8-64）。顺序即下拉里的顺序。
/// 第三项是屏幕宽高比标签，显示在下拉项右侧。
const RESOLUTION_PRESETS: [((u32, u32), &str, &str); 7] = [
	((1024, 768), "1024×768", "4:3"),
	((1280, 720), "1280×720", "16:9"),
	((1280, 800), "1280×800", "16:10"),
	((1600, 900), "1600×900", "16:9"),
	((1920, 1080), "1920×1080", "16:9"),
	((2560, 1440), "2560×1440", "16:9"),
	((3840, 2160), "3840×2160", "16:9"),
];

/// 分辨率下拉弹层的高度：「跟随窗口（自动 DPI + 兼容模式）+ 7 个预设 +
/// 分隔线 + 自定义」共 10 行，一屏放全，末行不该被裁进内部滚动区（半行最难点中）。
/// 与设置页字体下拉同理，高度只走 [`design::select_field`] 的 `menu_height`——
/// 在菜单内容里 `set_max_height` 会和它的滚动区打架。留了余量，
/// 内容不足时只是底部多一小段空白。
const RESOLUTION_MENU_HEIGHT: f32 = 360.0;

/// 分辨率防抖窗口。
///
/// 拖动窗口时可用区域每帧都在变，跟着每帧发请求会把 disp 通道灌满，
/// 服务端来不及重建显示上下文——现象是画面反复黑一下、最后尺寸不对。
/// 攒够这段安静时间再发。
const RESIZE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);

/// disp 通道允许的尺寸范围（`DISPLAY_CONTROL_MIN/MAX_MONITOR_WIDTH/HEIGHT`）。
const RESOLUTION_MIN: u32 = 200;
const RESOLUTION_MAX: u32 = 8192;

/// 「缩放」下拉（内容放大倍数）的档位。与 Windows「显示设置 → 缩放」一致
/// （100–500，25 的倍数里去掉不常用的 275/325/375/425/475）。
const DPI_OPTIONS: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// 远端分辨率控制状态（S8-64）。
#[derive(Debug, Clone, PartialEq)]
struct Resolution {
	/// 当前选中的预设；`None` = 自定义。
	preset: Option<(u32, u32)>,
	/// 自定义宽高（数字框里的值）。
	custom: (u32, u32),
	/// 跟随窗口：按可用区域自动算，优先于 `preset`。
	follow: bool,
	/// 跟随窗口的**兼容模式**：按逻辑点请求 + 本机放大（旧行为），不要求
	/// 远端兑现 DPI 缩放。仅 `follow` 为真时有意义。
	compat: bool,
	/// 待发送的目标与起始时刻（防抖）。
	pending: Option<((u32, u32), std::time::Instant)>,
	/// 上一次真正发出去的目标——避免拖动时把同一个尺寸重发。
	last_sent: Option<(u32, u32)>,
	/// disp 通道是否就绪（收到 `RdpStatus::DisplayReady` 才置位）。
	ready: bool,
	/// 最近一次失败的原因，显示在工具栏上。
	error: Option<String>,
	/// 连接时请求的尺寸。用来判断「用户还没改过」——没改过才允许
	/// 用远端真实尺寸校准工具栏。
	connection_size: (u32, u32),
}

impl Resolution {
	fn new(initial: (u32, u32)) -> Self {
		Self {
			// 初始尺寸通常就是连接的 1024×768，尽量落在预设上
			preset: RESOLUTION_PRESETS
				.iter()
				.map(|(size, _, _)| *size)
				.find(|size| *size == initial),
			custom: initial,
			follow: false,
			compat: false,
			pending: None,
			last_sent: Some(initial),
			ready: false,
			error: None,
			connection_size: initial,
		}
	}

	/// 用远端的真实尺寸校准工具栏（只在用户没改过分辨率时调用）。
	fn sync_to(&mut self, size: (u32, u32)) {
		self.preset = RESOLUTION_PRESETS
			.iter()
			.map(|(preset, _, _)| *preset)
			.find(|preset| *preset == size);
		self.custom = size;
		self.last_sent = Some(size);
	}

	/// 防抖到点、**且通道已就绪**时才取出真正要发的尺寸。
	///
	/// 通道没就绪就发，只会换回一条 `DisplayNotReady`：连接初期「跟随窗口」
	/// 的首次请求**必然**撞上这个窗口期，工具栏于是挂一条
	/// 「RDP 图形初始化失败」的红字，几秒后通道就绪才自己消失（用户实测：
	/// 「刚连上的时候经常出现，过一会又没了」）。
	///
	/// 这里干脆不发：`pending` 留着、`last_sent` 不动，等 `DisplayReady`
	/// 之后由同一帧的 `flush_resolution` 补发（那条状态还会清掉
	/// `last_sent`，保证「同一个尺寸也算重发一次」）。
	fn take_ready_request(&mut self) -> Option<(u32, u32)> {
		if !self.ready {
			return None;
		}
		let (size, since) = self.pending?;
		if since.elapsed() < RESIZE_DEBOUNCE {
			return None;
		}
		self.pending = None;
		if self.last_sent == Some(size) {
			return None;
		}
		self.last_sent = Some(size);
		Some(size)
	}

	/// 按主机记录里的设置初始化工具栏状态。
	///
	/// 记录里只存「跟随窗口 / 固定尺寸」，预设名要从尺寸**反查**——
	/// 不反查的话，重开一台设成 1600×900 的机器，下拉里显示的是
	/// 「1600×900」的裸数字（自定义档），跟用户上次点的预设名对不上。
	fn from_settings(settings: daisy_core::model::Resolution, initial: (u32, u32)) -> Self {
		let mut state = Self::new(initial);
		match settings {
			daisy_core::model::Resolution::FitWindow
			| daisy_core::model::Resolution::FitWindowAt { .. } => {
				state.follow = true;
				state.compat = false;
				state.preset = None;
			},
			daisy_core::model::Resolution::FitWindowCompat
			| daisy_core::model::Resolution::FitWindowCompatAt { .. } => {
				state.follow = true;
				state.compat = true;
				state.preset = None;
			},
			daisy_core::model::Resolution::Fixed { width, height } => {
				state.follow = false;
				state.compat = false;
				state.custom = (width, height);
				state.preset = RESOLUTION_PRESETS
					.iter()
					.map(|(size, _, _)| *size)
					.find(|size| *size == (width, height));
			},
		}
		state
	}

	/// 当前选择对应的可落库形式。
	///
	/// 越界时退回默认（跟随窗口）：数字框的范围已夹在 disp 允许区间内，
	/// 走到越界只可能是将来放宽了范围而这里没跟上。
	fn settings(&self) -> daisy_core::model::Resolution {
		if self.follow {
			// 把最近一次实际目标一起记下：下次**建连**直接用它，
			// 首帧就是正确分辨率，不再有「1280×800 → disp 收口」的跳变。
			// 自动 DPI 存的是物理像素目标，兼容模式存的是逻辑点目标。
			if self.compat {
				return match self.last_sent {
					Some((width, height)) => {
						daisy_core::model::Resolution::FitWindowCompatAt { width, height }
					},
					None => daisy_core::model::Resolution::FitWindowCompat,
				};
			}
			return match self.last_sent {
				Some((width, height)) => {
					daisy_core::model::Resolution::FitWindowAt { width, height }
				},
				None => daisy_core::model::Resolution::FitWindow,
			};
		}
		let (width, height) = self.preset.unwrap_or(self.custom);
		daisy_core::model::Resolution::fixed(width, height).unwrap_or_default()
	}

	/// 记下一个待发目标（防抖起点刷新）。
	///
	/// 同一个尺寸重复点不算改动——否则每帧都会把防抖计时重置，
	/// 永远发不出去。
	fn want(&mut self, size: (u32, u32)) {
		if self.last_sent == Some(size) {
			return;
		}
		if self.pending.is_some_and(|(pending, _)| pending == size) {
			return;
		}
		self.pending = Some((size, std::time::Instant::now()));
	}
}

/// 画面超出可用区域时的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overflow {
	/// 完整放得下，居中显示。
	Fits,
	/// 比可用区域大，但**这是故意的**（铺满）——居中后由面板裁掉四周。
	Crop,
	/// 比可用区域大且不该裁——交给滚动条，否则看不全。
	Scroll,
}

/// 缩放模式算出的画面几何。
#[derive(Debug, Clone, Copy, PartialEq)]
struct ScaleGeometry {
	/// 画面在界面里占的尺寸（逻辑点）。
	size: egui::Vec2,
	/// 超出可用区域时怎么办。
	overflow: Overflow,
}

/// 按缩放模式算画面该画多大。
///
/// **两种比例的基准不同，这是刻意的**：
///
/// - 适应窗口 / 铺满：相对**可用区域**（逻辑点）——用户想的是「填满窗口」；
///   内容放大倍数已经在远端请求尺寸上折算过（Fit/Fill 仍缩小远端分辨率），
///   这里只负责把远端画面填满窗口，不再重复乘。
/// - 原始大小 / 自定义：相对**设备像素**（要除以 `pixels_per_point`）——
///   「原始大小」的定义就是远端 1 像素 = 屏幕 1 像素，在 Retina 上不除掉倍率
///   就会被放大两倍、发糊。这两种模式保持所选分辨率为实际远端分辨率，
///   `content_zoom` 直接乘进本机显示比例（例如 1920×1080 + 500% 在自定义
///   100% 下显示成 4800×2700 逻辑点，超出窗口给滚动条）。
///
/// 两种基准在 `pixels_per_point == 1` 时完全一致，所以普通屏上看不出差别。
fn scale_geometry(
	mode: ScaleMode,
	factor: f32,
	content_zoom: f32,
	frame: egui::Vec2,
	avail: egui::Vec2,
	pixels_per_point: f32,
) -> ScaleGeometry {
	// 尺寸为 0 时除法会得到 inf/NaN。正常路径上 `frame` 已被上层挡掉，
	// 这里再兜一次，让这个纯函数对任意输入都有定义。
	if frame.x <= 0.0 || frame.y <= 0.0 || avail.x <= 0.0 || avail.y <= 0.0 {
		return ScaleGeometry {
			size: egui::Vec2::ZERO,
			overflow: Overflow::Fits,
		};
	}
	// 倍率为 0 会把尺寸算成无穷大，兜个底
	let ppp = if pixels_per_point > 0.0 {
		pixels_per_point
	} else {
		1.0
	};

	let content_zoom = if content_zoom.is_finite() && content_zoom > 0.0 {
		content_zoom
	} else {
		1.0
	};
	let scale = match mode {
		ScaleMode::Fit => (avail.x / frame.x).min(avail.y / frame.y),
		ScaleMode::Fill => (avail.x / frame.x).max(avail.y / frame.y),
		ScaleMode::Actual => content_zoom / ppp,
		ScaleMode::Custom => factor * content_zoom / ppp,
	};
	let size = frame * scale;
	let too_big = size.x > avail.x || size.y > avail.y;

	let overflow = match mode {
		// 铺满就是故意画大再裁，不给滚动条
		ScaleMode::Fill if too_big => Overflow::Crop,
		// 原始大小 / 自定义画大了应该能看全，而不是被裁掉一角
		ScaleMode::Actual | ScaleMode::Custom if too_big => Overflow::Scroll,
		_ => Overflow::Fits,
	};

	ScaleGeometry { size, overflow }
}

/// 无人值守验证用的输入脚本环境变量。
///
/// 合成系统级的键鼠事件需要辅助功能权限，脚本化点击被系统拦下，所以
/// 「应用自己的输入通道能不能把按键送到远端」没法靠外部工具验。这个钩子
/// 让会话出图后自动注入一组**结果可辨认**的输入，截图即可自证。
///
/// 只在自动化验证时设置。取值是一段用 `;` 分隔的脚本，每步是：
///
/// - `win+r` / `ctrl+a` / `enter` —— 组合键（`+` 连接，前面的是按住不放的修饰键）
/// - `type:xxx` —— 按 US 布局敲一串可打印 ASCII（大写与符号自动按 Shift）
/// - `wait:800` —— 停 800 毫秒（等远端弹出窗口、把焦点移过去）
/// - `move:640,400` —— 把指针移到桌面坐标
/// - `click:640,400` —— 在桌面坐标上点一下左键
/// - `wheel:640,400,-5` —— 在桌面坐标上滚 5 格（负数向下/向左）
///
/// 例：`win+r; wait:900; type:shutdown /l /t 0; wait:300; enter`
const SMOKE_INPUT_ENV: &str = "DAISY_SMOKE_RDP_KEY";

/// 输入脚本里相邻两步之间的间隔。
///
/// 不能零间隔连发：远端还需要时间把上一步的结果画出来（弹出「运行」对话框、
/// 把键盘焦点移进输入框）。400ms 是「够慢、又不至于让脚本跑很久」的经验值，
/// 个别更慢的步骤用 `wait:` 自己补。
const SMOKE_STEP_GAP: Duration = Duration::from_millis(400);

/// 无人值守验证用的缩放档位环境变量。
///
/// 四档渲染要能逐个截图核对，而点按钮做不到（脚本化点击被系统权限拦）。
/// 取值：`fit` / `fill` / `actual` / `custom`，覆盖主机记录里的设置。
const SMOKE_SCALE_ENV: &str = "DAISY_SMOKE_RDP_SCALE";

/// 无人值守验证用的 DPI 缩放环境变量。
///
/// DPI 改动必须等 disp 通道就绪后随下一次分辨率请求下发，脚本化点击被
/// 系统权限拦，留这个钩子走与用户点击完全相同的路径（覆盖主机记录里的值）。
/// 取值：`200` 这种百分比；非法值忽略。
const SMOKE_DPI_ENV: &str = "DAISY_SMOKE_RDP_DPI";

/// 无人值守验证用的分辨率环境变量。
///
/// 分辨率下拉是点击操作，脚本化点击被系统权限拦，所以留一个钩子：
/// 出图后自动走一遍**与用户点击完全相同**的路径
/// （`want` → 防抖 → `session.resize` → disp），截图即可核对远端有没有跟着变。
///
/// 取值：`1280x800` 这种形式；`follow` 表示切到「跟随窗口」。
const SMOKE_RESOLUTION_ENV: &str = "DAISY_SMOKE_RDP_RESOLUTION";

/// 无人值守验证：断开时直接跳到「已确认」的画面。
///
/// 告知框要人点「确定」，而脚本化点击被系统权限拦——没有这个开关，
/// 「点完之后那张空白页 + 重新连接按钮」只能靠碰运气截图。
/// 取值随意，存在即生效。
const SMOKE_ACK_ENV: &str = "DAISY_SMOKE_RDP_ACK";

/// 无人值守验证：把一组本地文件挂上**系统剪贴板**（S10）。
///
/// Finder 复制文件这一步无法脚本化（合成点击要辅助功能授权），
/// 留这个钩子走与 Finder 完全相同的路径：`pasteboard_files::put_files`
/// 写入 → 轮询读到 → 上报远端。取值：逗号分隔的文件路径。
/// 首帧后 [`SMOKE_CLIP_FILES_DELAY`] 触发。
const SMOKE_CLIP_FILES_ENV: &str = "DAISY_SMOKE_CLIP_FILES";

/// [`SMOKE_CLIP_FILES_ENV`] 的触发延时。
const SMOKE_CLIP_FILES_DELAY: Duration = Duration::from_secs(6);

/// 无人值守验证：模拟「用户在 Daisy 窗口里按 Cmd+V」。
///
/// 真实按键无法脚本化（合成事件要辅助功能授权），只能走应用自己的钩子。
/// 它验的是 [`RdpView::paste_clipboard_to_remote`] 这条路径——**剪贴板里是
/// 文件时不能退化成文本**（真机回归过：只报文本会把远端的文件列表覆盖掉）。
/// 值班：`1` 表示首帧后 [`SMOKE_PASTE_DELAY`] 触发一次。
const SMOKE_PASTE_ENV: &str = "DAISY_SMOKE_RDP_PASTE";

/// [`SMOKE_PASTE_ENV`] 的触发延时（要晚于文件挂上剪贴板的时刻）。
const SMOKE_PASTE_DELAY: Duration = Duration::from_secs(9);

/// 无人值守验证：按 [`SMOKE_SCALE_ENV`] 指定初始缩放档。
fn smoke_dpi() -> Option<u32> {
	let raw = std::env::var(SMOKE_DPI_ENV).ok()?;
	let dpi: u32 = raw.trim().parse().ok()?;
	if daisy_core::model::validate_dpi(dpi).is_err() {
		tracing::warn!("{SMOKE_DPI_ENV} 的取值「{raw}」不在 100–500（25 的倍数），已忽略");
		return None;
	}
	tracing::info!("无人值守 DPI 钩子：{dpi}%");
	Some(dpi)
}

fn smoke_scale() -> Option<ScaleSettings> {
	let raw = std::env::var(SMOKE_SCALE_ENV).ok()?;
	let mode = match raw.trim() {
		"fit" => ScaleMode::Fit,
		"fill" => ScaleMode::Fill,
		"actual" => ScaleMode::Actual,
		"custom" => ScaleMode::Custom,
		other => {
			tracing::warn!("{SMOKE_SCALE_ENV} 的取值「{other}」不认识，已忽略");
			return None;
		},
	};
	tracing::info!("无人值守缩放钩子：初始档位 {mode:?}");
	Some(ScaleSettings {
		mode,
		// 自定义档给一个能一眼看出比例差异的值
		factor: 1.5,
	})
}

/// 首帧之后等多久才注入。
///
/// **不能一拿到首帧就发**：首帧常在远端还在建立会话时就到了，那一刻的按键
/// 会被丢掉——实测连上 0.15 秒就发 `Win+R`，远端毫无反应。真实用户总是看到
/// 桌面之后才动手，所以这里也照着"等人看完再按"的节奏来。
const SMOKE_INPUT_DELAY: Duration = Duration::from_secs(3);

/// 视图当前状态。
enum ViewState {
	/// 正在连接（或已连上但还没收到第一帧）。
	Connecting,
	/// 有画面。
	Live,
	/// 已断开。
	///
	/// 分两段是刻意的：先弹框把话说清楚（用户当时多半在做别的事，
	/// 画面自己变空白等于什么都没说）；点了「确定」画面才清空，
	/// 只留一个「重新连接」入口。
	Ended {
		/// 断开原因：连接失败、服务端关闭、网络中断……
		reason: String,
		/// 告知框是否已经被确认过。
		acknowledged: bool,
		/// 这条会话**曾经出过画面**吗。
		///
		/// 用来区分「连上之后断了」和「压根没连上」——两者都说「已断开」
		/// 会让人以为刚才那条会话是被踢掉的，而实际是地址/凭据/网络的问题。
		ever_live: bool,
	},
}

/// 视图向应用层报告的动作。
///
/// 视图只负责「画 + 收集动作」，写库交给应用层——只有它手里有 `Store`
/// 与凭据（保存主机是整列覆盖，见 `main.rs::existing_secrets`）。
#[derive(Debug, Clone, PartialEq)]
pub enum RdpAction {
	/// 用户改了缩放设置。`host_id` 为 `None` 表示没有对应的主机记录，不落库。
	ScaleChanged {
		/// 来源主机主键。
		host_id: Option<i64>,
		/// 新的缩放设置。
		scale: ScaleSettings,
	},
	/// 用户改了远端分辨率，需要写回主机记录，「下次打开还是这个尺寸」。
	///
	/// 只改会话而不落库的话，关掉标签页再连就退回默认尺寸——
	/// 用户每次都要重挑一遍（这正是「记忆分辨率」要解决的问题）。
	ResolutionChanged {
		/// 来源主机主键。
		host_id: Option<i64>,
		/// 新的分辨率来源（跟随窗口 / 固定尺寸）。
		resolution: daisy_core::model::Resolution,
	},
	/// 用户改了远端 DPI 缩放，同样要写回主机记录。
	///
	/// Retina 上「跟随窗口」把设备像素当分辨率下发，不配缩放的话远端
	/// 按 100% 渲染超大桌面、字小到看不清——这个下拉就是给用户的旋钮。
	DpiChanged {
		/// 来源主机主键。
		host_id: Option<i64>,
		/// 新的 DPI 缩放百分比（100–500）。
		dpi: u32,
	},
	/// 剪贴板操作的结果，需要给用户一个可见反馈（S8-63）。
	///
	/// **剪贴板静默失败最难查**：按了 Cmd+C 什么都没发生，
	/// 用户只会以为键盘坏了。所以成功与失败都要说一声。
	Notice {
		/// 要显示的文案。
		text: String,
		/// 是否是错误（错误用警告色）。
		is_error: bool,
	},
	/// 用户增删了「组合键」菜单里的自定义组合键，需要写回配置。
	ShortcutsChanged {
		/// 新的自定义组合键列表。
		shortcuts: Vec<RdpShortcut>,
	},
	/// 首次见到这台机器的证书，指纹需要记入库（S8-65）。
	///
	/// 视图不碰数据库（见 `rdp_session` 的说明），只把事实交给应用层。
	TrustCertificate {
		/// 主机地址。
		host: String,
		/// 端口。
		port: u16,
		/// 规范化指纹。
		fingerprint: String,
		/// 证书使用者。
		subject: Option<String>,
		/// 签发者。
		issuer: Option<String>,
	},
}

/// 一条 RDP 会话的链路读数，供底部状态栏显示。
///
/// 两项都是**实测**而非估算：带宽来自服务端发起的测量窗口（`autodetect`），
/// 帧率来自本机真正画上屏的帧数。RTT 暂不做——Windows 主机在会话期内
/// 持续测带宽，但**不发 RTT 测量请求**，客户端角色下那个读数恒为 0，
/// 显示出来只会让人以为链路是 0ms。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkStats {
	/// 实测带宽（kbps）。`None` 表示服务端还没发过测量窗口（非 Windows 主机
	/// 或刚连上）。
	pub bandwidth_kbps: Option<u64>,
	/// 最近一个统计窗口的帧率（帧/秒）。`None` 表示还没攒够一个窗口。
	pub fps: Option<f32>,
}

impl LinkStats {
	/// 带宽文案：`1.2 Mbps` / `860 kbps` / `—`。
	///
	/// 大于 1000 kbps 换成 Mbps 是照 mstsc 的读法——「12000 kbps」要在
	/// 状态栏数位数，`12.0 Mbps` 一眼就有量级感。
	#[must_use]
	pub fn bandwidth_text(&self) -> String {
		match self.bandwidth_kbps {
			Some(kbps) if kbps >= 1000 => format!("{:.1} Mbps", kbps as f64 / 1000.0),
			Some(kbps) => format!("{kbps} kbps"),
			None => "—".to_string(),
		}
	}

	/// 帧率文案：`30 fps` / `—`。
	///
	/// 桌面静止时 RDP 一帧都不发，读数会落到 0——这是事实，照实显示
	/// （mstsc 的状态栏也会掉到 0）。
	#[must_use]
	pub fn fps_text(&self) -> String {
		match self.fps {
			Some(fps) => format!("{:.0} fps", fps.max(0.0)),
			None => "—".to_string(),
		}
	}
}

/// 帧率统计器：按固定窗口把「帧数 ÷ 真实经过时长」折成帧率。
///
/// 单拎成一个类型是为了能直接测——[`RdpView::new`] 会真起一条会话线程，
/// 单测里造不出来。窗口偶尔被拖长（切走标签页时不重绘）也没关系：除的是
/// 真实经过时长，不是窗口标称长度。
#[derive(Debug)]
struct FpsMeter {
	/// 当前窗口的起点。
	window_at: std::time::Instant,
	/// 本窗口内已记的帧数。
	frames: u32,
	/// 上一个窗口算出的帧率。`None` 表示还没攒够一个完整窗口。
	rate: Option<f32>,
}

impl FpsMeter {
	/// 从此刻开始统计。
	fn new() -> Self {
		Self {
			window_at: std::time::Instant::now(),
			frames: 0,
			rate: None,
		}
	}

	/// 丢掉已有样本（重连 / 断开时用）。
	fn reset(&mut self) {
		*self = Self::new();
	}

	/// 记一帧，窗口到点就结算。
	///
	/// 结算用**本窗口已经过去的那些帧**（不含当前这帧）：这样「每秒整 2 帧」
	/// 一定算出 2.0，而不是 2.25 之类的抖动。当前这帧落到新窗口里。
	fn record(&mut self, now: std::time::Instant) {
		let elapsed = now.duration_since(self.window_at);
		if elapsed >= FPS_WINDOW {
			self.rate = Some(self.frames as f32 / elapsed.as_secs_f32());
			self.frames = 0;
			self.window_at = now;
		}
		self.frames = self.frames.saturating_add(1);
	}

	/// 当前帧率（帧/秒）。
	///
	/// 窗口过去一整拍还没有任何新帧，就是 0——桌面静止时 RDP 一帧都不发，
	/// 报上一帧的读数会让人以为画面在动（mstsc 的状态栏同样掉到 0）。
	fn rate(&self) -> Option<f32> {
		if self.frames == 0 && self.window_at.elapsed() >= FPS_WINDOW {
			return Some(0.0);
		}
		self.rate
	}
}

/// 一条 RDP 会话的视图。
pub struct RdpView {
	/// 标签标题。
	title: String,
	/// 会话（后台线程 + 通道）。
	session: RdpSession,
	/// 连接参数。**必须留一份**：`RdpSession::spawn` 会把它吃掉，
	/// 用户点「重新连接」时没有第二份可用了。
	params: ConnectionParams,
	/// 显示状态。
	state: ViewState,
	/// 已上传的纹理。
	texture: Option<egui::TextureHandle>,
	/// 纹理对应的帧序号，用来跳过重复上传。
	uploaded_seq: u64,
	/// 按当前画面比例缩放后的系统自定义光标（不是画进画面帧）。
	///
	/// `eframe` 按 `Arc` 指针去重，复用同一个 `CustomCursorImage` 不会每帧
	/// 重复向 OS 上传位图。
	cursor_image: Option<egui::CustomCursorImage>,
	/// 服务端下发的原始光标位图（远端像素单位），缩放时从这里重采样。
	cursor_sprite: Option<daisy_rdp::CursorSprite>,
	/// `cursor_image` 对应的 `(光标序号, 缩放千分比)`，避免每帧重采样。
	cursor_image_key: Option<(u64, [u32; 2])>,
	/// 服务端是否明确要求**隐藏**光标（`SYSPTR_NULL`）。
	///
	/// 为真时不显示远端光标，但本机光标在画布上仍必须藏住——
	/// 服务端要的是「完全看不到指针」，不是「换回本机箭头」。
	cursor_hidden: bool,
	/// 已接收光标的序号，用来跳过重复处理。
	cursor_seq: u64,
	/// 当前画面的像素尺寸（绘制时按它做等比缩放）。
	frame_size: [u32; 2],
	/// 上一次发给远端的桌面坐标。
	///
	/// 指针每帧都在动，但换算到桌面坐标后常常是同一个像素——重复发没有
	/// 意义，还会把输入队列灌满。
	last_pointer: Option<(u16, u16)>,
	/// 滚轮不足一格的余量（触控板是连续位移，见 [`drain_notches`]）。
	wheel_accum: egui::Vec2,
	/// 已按下、尚未抬起的远端鼠标按键。
	///
	/// 追踪它是为了防「按键卡住」：拖动时按下落在画面内、抬起可能已经在
	/// 画面外，只按坐标过滤就会漏掉抬起事件，远端于是永远处于按住状态——
	/// 用户只能重连。
	remote_buttons: [bool; BUTTON_SLOTS],
	/// 本地缩放设置（不改远端分辨率）。
	scale: ScaleSettings,
	/// 来源主机。`None` 表示没有对应记录，改缩放不落库。
	host_id: Option<i64>,
	/// 库里记录的这台机器的证书指纹（S8-65）。`None` 表示首连。
	///
	/// 收到首连上报后会更新成本次的指纹——同一标签页内重连就不会重复提示。
	expected_cert: Option<String>,
	/// 待上报给应用层的动作。
	pending: Option<RdpAction>,
	/// 「组合键」菜单里的自定义组合键（来自应用配置，改动经应用层落盘）。
	shortcuts: Vec<RdpShortcut>,
	/// 自定义组合键管理对话框是否打开。
	shortcuts_open: bool,
	/// 新增自定义组合键表单：显示名称。
	new_shortcut_name: String,
	/// 新增自定义组合键表单：组合键文本。
	new_shortcut_keys: String,
	/// 新增自定义组合键校验失败时的提示。
	shortcut_error: Option<String>,
	/// 最近一次**已同步**的剪贴板文本（S8-63）。
	///
	/// 双向同步靠它防回环：远端推来的写进本地剪贴板后，本地轮询会又
	/// 读到同一段——不记住就会再推回去，两边乒乓。
	last_synced: String,
	/// 最近一次**已上报**给远端的那批文件的 `changeCount`（S10，防重复上报）。
	///
	/// 用序号而不是路径比对：用户对同一批文件再按一次 Cmd+C 会拿到新的
	/// 序号，理应重新上报（上一次远端可能没收到）。
	last_files_change_count: Option<i64>,
	/// 上一次**上报文件格式列表**的时刻。
	///
	/// 粘贴时要据此判断「要不要再报一遍」：**重复上报同一批文件会把
	/// Windows 的粘贴流程搞坏**——真机对照实测，粘贴时重报一次，
	/// rdpclip 就变成反复索要描述表、一次不问大小，文件永远不落盘；
	/// 不重报（只注入 Ctrl+V）则正常问大小并取内容。
	last_files_announced_at: Option<std::time::Instant>,
	/// 我们**刚写进**本地剪贴板的那批文件的 `changeCount`。
	///
	/// 远端文件下载完会挂上本地剪贴板（Finder 里 Cmd+V 就能粘），
	/// 这次写入自己也会让轮询看到一份「新的」文件列表——
	/// 用序号认出是自己写的，不往远端回推，否则乒乓。
	pushed_file_change_count: Option<i64>,
	/// 刚写进本地剪贴板的那批文件的**路径集合**（按路径判重的兜底）。
	///
	/// Windows 上 `GetClipboardSequenceNumber` 是系统全局序号，rdpclip 在
	/// RDP 会话里持续同步剪贴板会让它频繁变化——光靠序号判重会在几十
	/// 毫秒内失效，于是「刚从远端下载的文件」被当成「本地新复制」回推
	/// 远端，形成乒乓、剪贴板状态错乱（真机 2026-11-23：02:37:08 挂上
	/// 本地剪贴板，02:37:33 又被回推远端）。macOS 的 `changeCount` 是
	/// 应用级、稳定得多，所以只有 Windows 暴露这个差异。
	/// 路径集合相同就认定是自己写的，与序号判重取「或」。
	pushed_file_paths: Option<Vec<std::path::PathBuf>>,
	/// 上次轮询本地剪贴板的时刻（系统没有变更事件，只能定时看）。
	last_clip_poll: std::time::Instant,
	/// 是否已提示过「远端 → 本地不可用」（每条会话只提示一次）。
	warned_no_remote_clip: bool,
	/// 这一帧是否画了远端光标（画了就必须把本机光标藏掉）。
	///
	/// 放在字段里而不是就地调用，是因为本帧后面还有工具栏/面板会再调
	/// `set_cursor_icon`——本机箭头会顶回来，和远端光标同时出现。
	hide_local_cursor: bool,
	/// 用户是否按过复制快捷键（用来判断该不该提示）。
	///
	/// **不能无条件提示**：得等用户真的在远端复制过才说，
	/// 否则又会变成第 5 轮那种「必然误报」的提示。
	user_tried_remote_copy: bool,
	/// 最近一次「按复制快捷键」的时刻。
	///
	/// **必须留出等待时间**：广播是服务端主动发的，从按键到数据落地
	/// 快则几十毫秒、慢则数百毫秒。原来的判定是「按下即检查」，
	/// 于是每次按 Cmd+C 都会立刻弹一条红色「服务端未广播剪贴板变化」
	/// ——功能正常也像坏了，而且 `warned_no_remote_clip` 只提示一次，
	/// 真出问题时反而没提示了。
	copy_attempt_at: Option<std::time::Instant>,
	/// 无人值守验证的输入脚本（见 [`SMOKE_INPUT_ENV`]）。解析一次，之后按下标推进。
	smoke_steps: Option<Vec<Step>>,
	/// 脚本执行到第几步。
	smoke_cursor: usize,
	/// 下一步最早什么时候可以发；`None` 表示立即可发。
	smoke_next_at: Option<std::time::Instant>,
	/// 无人值守验证的分辨率钩子是否已经触发（见 [`SMOKE_RESOLUTION_ENV`]）。
	smoke_resolution_sent: bool,
	/// 首帧到达的时刻，用来给无人值守注入计时（见 [`SMOKE_INPUT_DELAY`]）。
	first_frame_at: Option<std::time::Instant>,
	/// 无人值守验证的文件剪贴板钩子（见 [`SMOKE_CLIP_FILES_ENV`]）。
	///
	/// `(要挂上剪贴板的文件, 触发时刻)`；触发时刻消费后置 `None`。
	smoke_clip_files: Option<(Vec<std::path::PathBuf>, Option<std::time::Instant>)>,
	/// 无人值守验证的「按 Cmd+V」钩子（见 [`SMOKE_PASTE_ENV`]）。
	smoke_paste_at: Option<std::time::Instant>,
	/// 远端分辨率控制（S8-64）。
	resolution: Resolution,
	/// 已经上报给应用层（从而已落库）的分辨率选择。
	///
	/// 用它做「有没有新变化」的判据：和上一帧比会在 `pending` 被占用时丢改动，
	/// 和这个值比则会在下一次有空槽时补报。
	reported_resolution: daisy_core::model::Resolution,
	/// 内容放大倍数（百分比）。默认 100% = 原样。
	///
	/// - 适应窗口 / 铺满：远端按 1/倍数 渲染，绘制层放大铺满画布；
	/// - 原始大小 / 自定义：保持所选远端分辨率，绘制层直接按倍数放大画面。
	dpi: u32,
	/// 上次已落库的 DPI 值——变化检测的基准（与 `reported_resolution` 同理）。
	reported_dpi: u32,
	/// 本次会话下发给远端的 DPI 缩放百分比（GCC `DesktopScaleFactor`）。
	///
	/// 只有 100（不缩放）和 200（自动 DPI 模式在 Retina 上）两种取值；
	/// 它决定「跟随窗口」的目标是物理像素还是逻辑点，以及每次 disp 分辨率
	/// 请求里带的缩放字段。远端 DPI 在连接时经 GCC 确定，disp 改不了，
	/// 所以它和期望值不一致时界面会重连一次（见 `desired_remote_dpi`）。
	remote_dpi: u32,
	/// 帧率统计器（窗口累计，见 [`FpsMeter`]）。
	fps: FpsMeter,
	/// 上一帧画面可用区域的逻辑尺寸——「跟随窗口」按它算目标分辨率。
	///
	/// 存上一帧是因为工具栏画在画面之前，那一帧还量不到这次的高度。
	/// 差一帧对防抖窗口（300ms）没有影响。
	avail: egui::Vec2,
	/// 当前窗口的像素密度（Retina 上 2.0）。
	///
	/// 两个用途：自动 DPI 模式下把可用区域换算成**物理像素**（目标分辨率、
	/// 逐像素清晰）；以及 `scale_geometry` 里原始大小 / 自定义的比例基准。
	/// 每帧在 [`Self::poll`] 开头刷新：`flush_resolution` 手里没有 `ctx`。
	pixels_per_point: f32,
	/// 画面是否独立到了单独窗口。
	///
	/// 独立窗口只是**换一个视口画同一份纹理**：会话、输入、缩放全都不搬家，
	/// 所以收回标签页时不会重连，远端也不会感知到任何变化。
	detached: bool,
	/// 独立窗口的视口 id（每个视图唯一，见 [`NEXT_VIEW_ID`]）。
	detached_id: egui::ViewportId,
	/// 独立窗口是否全屏。
	detached_fullscreen: bool,
	/// 上一次下发的全屏状态。
	///
	/// 用它做「状态变了才发」的判据：每帧都发 `Fullscreen` 会让窗口管理器
	/// 每帧判断一次进出全屏，macOS 上表现为动画反复重放。
	detached_fullscreen_sent: Option<bool>,
	/// 无人值守钩子是否已经触发过独立窗口。
	smoke_detached: bool,
}

/// 解析 `"x,y"`，任一不是 0..=65535 的整数就返回 `None`。
fn parse_point(spec: &str) -> Option<(u16, u16)> {
	let (x, y) = spec.split_once(',')?;
	Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// 无人值守输入脚本的一步。写法见 [`SMOKE_INPUT_ENV`]。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
	/// 把指针移到桌面坐标。
	Move(u16, u16),
	/// 在桌面坐标上点一下左键。
	Click(u16, u16),
	/// 按住左键从 (x1,y1) 拖到 (x2,y2)，中间插 `steps` 次移动。
	///
	/// 拖动是**刷新最密**的操作：服务端会连发多个 UPDATE PDU，
	/// 快照落在批次中间就会看到「窗口已到新位置、旧位置还有残影」。
	/// 有了这一步，撕裂能无人值守复现，不必靠人眼描述。
	Drag(u16, u16, u16, u16, u16),
	/// 在桌面坐标上滚若干格（正数向上/向右）。
	Wheel(u16, u16, i16),
	/// 按 US 布局敲一串可打印 ASCII。
	Type(String),
	/// 停一会儿再继续。
	Wait(Duration),
	/// 组合键：除最后一个以外的都按住不放，最后一个敲一下。
	Chord(Vec<RdpKey>),
}

/// 把脚本串解析成步骤。`;` 分隔，空步忽略。
fn parse_script(spec: &str) -> Result<Vec<Step>, String> {
	let mut steps = Vec::new();
	for raw in spec.split(';') {
		let step = raw.trim();
		if step.is_empty() {
			continue;
		}
		if let Some(rest) = step.strip_prefix("move:") {
			let point = parse_point(rest).ok_or_else(|| format!("坐标「{rest}」不是 x,y"))?;
			steps.push(Step::Move(point.0, point.1));
		} else if let Some(rest) = step.strip_prefix("wheel:") {
			// x,y,格数 —— 三个数字，分开解析才报得清是哪一个不对
			let parts: Vec<&str> = rest.split(',').collect();
			let bad = || format!("滚轮参数「{rest}」不是 x,y,格数");
			if parts.len() != 3 {
				return Err(bad());
			}
			let x: u16 = parts[0].trim().parse().map_err(|_| bad())?;
			let y: u16 = parts[1].trim().parse().map_err(|_| bad())?;
			let notches: i16 = parts[2].trim().parse().map_err(|_| bad())?;
			steps.push(Step::Wheel(x, y, notches));
		} else if let Some(rest) = step.strip_prefix("click:") {
			let point = parse_point(rest).ok_or_else(|| format!("坐标「{rest}」不是 x,y"))?;
			steps.push(Step::Click(point.0, point.1));
		} else if let Some(rest) = step.strip_prefix("drag:") {
			// x1,y1,x2,y2[,步数]
			let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
			let bad = || format!("拖动参数「{rest}」应为 x1,y1,x2,y2[,步数]");
			if parts.len() != 4 && parts.len() != 5 {
				return Err(bad());
			}
			let n =
				|i: usize| -> Result<u16, String> { parts[i].parse::<u16>().map_err(|_| bad()) };
			let steps_count = if parts.len() == 5 {
				parts[4].parse::<u16>().map_err(|_| bad())?
			} else {
				12
			};
			steps.push(Step::Drag(n(0)?, n(1)?, n(2)?, n(3)?, steps_count.max(1)));
		} else if let Some(text) = step.strip_prefix("type:") {
			// 只保证 US 布局的 ASCII：非 ASCII 要么发不出去，要么在远端变成别的字，
			// 与其静默出错不如在解析阶段就拦下
			if let Some(bad) = text.chars().find(|c| char_key(*c).is_none()) {
				return Err(format!("字符「{bad}」不在可敲范围内（仅 US 布局 ASCII）"));
			}
			steps.push(Step::Type(text.to_owned()));
		} else if let Some(ms) = step.strip_prefix("wait:") {
			let ms: u64 = ms
				.trim()
				.parse()
				.map_err(|_| format!("毫秒「{ms}」不是整数"))?;
			steps.push(Step::Wait(Duration::from_millis(ms)));
		} else {
			let mut keys = Vec::new();
			for name in step.split('+') {
				let key = key_by_name(name).ok_or_else(|| format!("不认识的键名「{name}」"))?;
				keys.push(key);
			}
			steps.push(Step::Chord(keys));
		}
	}
	if steps.is_empty() {
		return Err("脚本是空的".to_owned());
	}
	Ok(steps)
}

/// 键名（或单个字符）→ 按键。名字大小写不敏感。
fn key_by_name(name: &str) -> Option<RdpKey> {
	// 允许 `Page Up`、`Print Screen` 这类带空格的写法：比较前把空白去掉。
	let name = name
		.trim()
		.to_ascii_lowercase()
		.chars()
		.filter(|c| !c.is_whitespace())
		.collect::<String>();
	if let Some(number) = name.strip_prefix('f')
		&& let Ok(index) = number.parse::<usize>()
		&& (1..=24).contains(&index)
	{
		return Some(FUNCTION_KEYS[index - 1]);
	}
	Some(match name.as_str() {
		"win" | "super" => RdpKey::SuperLeft,
		"ctrl" | "control" => RdpKey::ControlLeft,
		"shift" => RdpKey::ShiftLeft,
		"alt" => RdpKey::AltLeft,
		"enter" | "return" => RdpKey::Enter,
		"numpadenter" | "numenter" => RdpKey::NumpadEnter,
		"tab" => RdpKey::Tab,
		"esc" | "escape" => RdpKey::Escape,
		"space" => RdpKey::Space,
		"backspace" => RdpKey::Backspace,
		"delete" | "del" => RdpKey::Delete,
		"insert" | "ins" => RdpKey::Insert,
		"up" | "arrowup" => RdpKey::ArrowUp,
		"down" | "arrowdown" => RdpKey::ArrowDown,
		"left" | "arrowleft" => RdpKey::ArrowLeft,
		"right" | "arrowright" => RdpKey::ArrowRight,
		"home" => RdpKey::Home,
		"end" => RdpKey::End,
		"pageup" | "pgup" => RdpKey::PageUp,
		"pagedown" | "pgdn" => RdpKey::PageDown,
		"printscreen" | "prtsc" | "print" => RdpKey::PrintScreen,
		"pause" => RdpKey::Pause,
		"capslock" | "caps" => RdpKey::CapsLock,
		"numlock" => RdpKey::NumLock,
		"scrolllock" => RdpKey::ScrollLock,
		"menu" | "apps" => RdpKey::Menu,
		"numpadadd" | "numadd" => RdpKey::NumpadAdd,
		"numpadsubtract" | "numsub" => RdpKey::NumpadSubtract,
		"numpadmultiply" | "nummul" => RdpKey::NumpadMultiply,
		"numpaddivide" | "numdiv" => RdpKey::NumpadDivide,
		"numpaddecimal" | "numdecimal" => RdpKey::NumpadDecimal,
		// 单个字符走字符表（`a`、`7`、`/`）
		other => {
			let mut chars = other.chars();
			let first = chars.next()?;
			if chars.next().is_some() {
				return None;
			}
			char_key(first)?.0
		},
	})
}

/// F1–F24 按键表（`f1`…`f24` 按序号取）。
const FUNCTION_KEYS: [RdpKey; 24] = [
	RdpKey::F1,
	RdpKey::F2,
	RdpKey::F3,
	RdpKey::F4,
	RdpKey::F5,
	RdpKey::F6,
	RdpKey::F7,
	RdpKey::F8,
	RdpKey::F9,
	RdpKey::F10,
	RdpKey::F11,
	RdpKey::F12,
	RdpKey::F13,
	RdpKey::F14,
	RdpKey::F15,
	RdpKey::F16,
	RdpKey::F17,
	RdpKey::F18,
	RdpKey::F19,
	RdpKey::F20,
	RdpKey::F21,
	RdpKey::F22,
	RdpKey::F23,
	RdpKey::F24,
];

/// 把「组合键」菜单里的组合键文本解析成按键序列。
///
/// 例：`Ctrl+Alt+End` → `[ControlLeft, AltLeft, End]`。大小写不敏感，
/// 允许 `+` 两侧有空格；空文本、多余 `+` 或不认识的键名都报错。
fn parse_chord(spec: &str) -> Result<Vec<RdpKey>, String> {
	let spec = spec.trim();
	if spec.is_empty() {
		return Err("组合键不能为空".to_string());
	}
	let mut keys = Vec::new();
	for raw in spec.split('+') {
		let name = raw.trim();
		if name.is_empty() {
			return Err("组合键格式有误（多余的 +）".to_string());
		}
		let key = key_by_name(name).ok_or_else(|| format!("不认识的键名「{name}」"))?;
		keys.push(key);
	}
	Ok(keys)
}

/// 字母 → 按键。用表而不是 26 个分支：加变体时编译器会提醒补齐。
const LETTER_KEYS: [RdpKey; 26] = [
	RdpKey::A,
	RdpKey::B,
	RdpKey::C,
	RdpKey::D,
	RdpKey::E,
	RdpKey::F,
	RdpKey::G,
	RdpKey::H,
	RdpKey::I,
	RdpKey::J,
	RdpKey::K,
	RdpKey::L,
	RdpKey::M,
	RdpKey::N,
	RdpKey::O,
	RdpKey::P,
	RdpKey::Q,
	RdpKey::R,
	RdpKey::S,
	RdpKey::T,
	RdpKey::U,
	RdpKey::V,
	RdpKey::W,
	RdpKey::X,
	RdpKey::Y,
	RdpKey::Z,
];

/// `'1'..'9'` 的按键（`'0'` 在键盘上排在 9 后面，单独处理）。
const DIGIT_KEYS: [RdpKey; 9] = [
	RdpKey::Digit1,
	RdpKey::Digit2,
	RdpKey::Digit3,
	RdpKey::Digit4,
	RdpKey::Digit5,
	RdpKey::Digit6,
	RdpKey::Digit7,
	RdpKey::Digit8,
	RdpKey::Digit9,
];

/// 一个可打印 ASCII 字符 → (按键, 要不要按住 Shift)。
///
/// 按 **US 布局**算：远端 Windows 若用别的布局，符号会错位，字母数字不受影响。
fn char_key(c: char) -> Option<(RdpKey, bool)> {
	let plain = match c {
		'a'..='z' => LETTER_KEYS[(c as u8 - b'a') as usize],
		'A'..='Z' => return Some((LETTER_KEYS[(c as u8 - b'A') as usize], true)),
		'1'..='9' => DIGIT_KEYS[(c as u8 - b'1') as usize],
		'0' => RdpKey::Digit0,
		' ' => RdpKey::Space,
		'-' => RdpKey::Minus,
		'=' => RdpKey::Equals,
		'[' => RdpKey::OpenBracket,
		']' => RdpKey::CloseBracket,
		'\\' => RdpKey::Backslash,
		';' => RdpKey::Semicolon,
		'\'' => RdpKey::Quote,
		',' => RdpKey::Comma,
		'.' => RdpKey::Period,
		'/' => RdpKey::Slash,
		'`' => RdpKey::Backtick,
		// 以下是同一颗键 + Shift 的上档字符
		'!' => return Some((RdpKey::Digit1, true)),
		'@' => return Some((RdpKey::Digit2, true)),
		'#' => return Some((RdpKey::Digit3, true)),
		'$' => return Some((RdpKey::Digit4, true)),
		'%' => return Some((RdpKey::Digit5, true)),
		'^' => return Some((RdpKey::Digit6, true)),
		'&' => return Some((RdpKey::Digit7, true)),
		'*' => return Some((RdpKey::Digit8, true)),
		'(' => return Some((RdpKey::Digit9, true)),
		')' => return Some((RdpKey::Digit0, true)),
		'_' => return Some((RdpKey::Minus, true)),
		'+' => return Some((RdpKey::Equals, true)),
		'{' => return Some((RdpKey::OpenBracket, true)),
		'}' => return Some((RdpKey::CloseBracket, true)),
		'|' => return Some((RdpKey::Backslash, true)),
		':' => return Some((RdpKey::Semicolon, true)),
		'"' => return Some((RdpKey::Quote, true)),
		'<' => return Some((RdpKey::Comma, true)),
		'>' => return Some((RdpKey::Period, true)),
		'?' => return Some((RdpKey::Slash, true)),
		'~' => return Some((RdpKey::Backtick, true)),
		_ => return None,
	};
	Some((plain, false))
}

/// 一条按键事件。
fn key_event(key: RdpKey, down: bool) -> InputEvent {
	InputEvent::Key {
		key,
		down,
		repeat: false,
	}
}

/// 自定义组合键对话框里的一行小标签。
fn combo_row_label(ui: &mut egui::Ui, text: &str, tokens: &design::Tokens) {
	ui.add(
		egui::Label::new(
			egui::RichText::new(text)
				.size(design::FONT_BASE)
				.color(tokens.text_dim),
		)
		.selectable(false),
	);
}

/// 敲一串文本的事件序列。
fn type_events(text: &str) -> Vec<InputEvent> {
	let mut events = Vec::new();
	for c in text.chars() {
		let Some((key, shift)) = char_key(c) else {
			continue;
		};
		if shift {
			events.push(key_event(RdpKey::ShiftLeft, true));
		}
		events.push(key_event(key, true));
		events.push(key_event(key, false));
		if shift {
			events.push(key_event(RdpKey::ShiftLeft, false));
		}
	}
	events
}

/// 组合键的事件序列：修饰键按下 → 主键按下抬起 → 修饰键**逆序**抬起。
fn chord_events(keys: &[RdpKey]) -> Vec<InputEvent> {
	let Some((&last, modifiers)) = keys.split_last() else {
		return Vec::new();
	};
	let mut events = Vec::with_capacity(modifiers.len() * 2 + 2);
	for &key in modifiers {
		events.push(key_event(key, true));
	}
	events.push(key_event(last, true));
	events.push(key_event(last, false));
	for &key in modifiers.iter().rev() {
		events.push(key_event(key, false));
	}
	events
}

impl RdpView {
	/// 起一条会话并返回视图。连接在后台进行，界面先显示「连接中」。
	///
	/// `host_id` 与 `scale` 来自主机记录：缩放是**每台主机各自的偏好**，
	/// 换一台机器就该按那台的设置显示，而不是沿用上一条会话的。
	///
	/// `settings` 同理——它决定工具栏初始显示「跟随窗口」还是某个预设，
	/// 也是「上次用的分辨率」得以延续的地方。
	pub fn new(
		title: String,
		params: ConnectionParams,
		host_id: Option<i64>,
		display: daisy_core::model::DisplaySettings,
		expected_cert: Option<String>,
		pixels_per_point: f32,
	) -> Self {
		// 先把尺寸取出来——`params` 马上要交给会话线程（留一份给重连）
		// 顺手把过期的剪贴板缓存清掉（每次进程只跑一次）。
		sweep_stale_staging();
		let scale = smoke_scale().unwrap_or(display.scale);
		let dpi = smoke_dpi().unwrap_or(display.dpi);
		let resolution = display.resolution;
		// 远端 DPI 缩放：只有自动 DPI 模式在高像素密度屏上才让远端按 200% 渲染。
		// 必须在建连前写进参数（GCC 只在连接时发一次；disp 改不了会话 DPI）。
		let remote_dpi = desired_remote_dpi(
			is_follow_resolution(resolution),
			is_compat_resolution(resolution),
			pixels_per_point,
		);
		// 建连尺寸同样按倍数缩小：否则首帧是「100% 大小」的桌面，
		// disp 收口后才变成本意尺寸——用户会看到画面先小后大跳一次。
		let start = scaled_size(
			(params.width, params.height),
			remote_zoom_percent(scale.mode, dpi),
		);
		let mut params = params;
		params.width = start.0;
		params.height = start.1;
		params.dpi_scale = remote_dpi;
		let frame_size = [params.width, params.height];
		let session = RdpSession::spawn(params.clone(), expected_cert.clone());
		// Windows：mstsc 同款延迟渲染——收到描述表只存清单，粘贴时才拉字节。
		// 必须在任何描述表到达前打开。
		//
		// **macOS 不启用**：Finder 的粘贴（右键「粘贴项目」/ Cmd+V）只认磁盘上
		// 真实存在的 `public.file-url`；File Promise 是拖放机制，塞进剪贴板后
		// Finder 认为没有可粘贴的东西（实测 `readObjectsForClasses:@[NSURL]`
		// 返回 0 个，右键菜单里根本没有「粘贴项目」）。所以 mac 走
		// 「先落盘再挂 file-url」，代价是复制后要等下载完才能粘贴。
		#[cfg(target_os = "windows")]
		session.set_deferred_mode(true);
		Self {
			title,
			session,
			params,
			expected_cert,
			state: ViewState::Connecting,
			texture: None,
			uploaded_seq: 0,
			cursor_image: None,
			cursor_sprite: None,
			cursor_image_key: None,
			cursor_hidden: false,
			cursor_seq: 0,
			frame_size,
			last_pointer: None,
			wheel_accum: egui::Vec2::ZERO,
			remote_buttons: [false; BUTTON_SLOTS],
			scale,
			host_id,
			pending: None,
			shortcuts: Vec::new(),
			shortcuts_open: false,
			new_shortcut_name: String::new(),
			new_shortcut_keys: String::new(),
			shortcut_error: None,
			smoke_steps: None,
			smoke_cursor: 0,
			smoke_next_at: None,
			smoke_resolution_sent: false,
			last_synced: String::new(),
			last_files_change_count: None,
			last_files_announced_at: None,
			pushed_file_change_count: None,
			pushed_file_paths: None,
			last_clip_poll: std::time::Instant::now(),
			warned_no_remote_clip: false,
			pixels_per_point,
			hide_local_cursor: false,
			user_tried_remote_copy: false,
			copy_attempt_at: None,
			first_frame_at: None,
			smoke_clip_files: std::env::var(SMOKE_CLIP_FILES_ENV).ok().map(|spec| {
				let paths: Vec<std::path::PathBuf> = spec
					.split(',')
					.map(str::trim)
					.filter(|part| !part.is_empty())
					.map(std::path::PathBuf::from)
					.collect();
				(
					paths,
					Some(std::time::Instant::now() + SMOKE_CLIP_FILES_DELAY),
				)
			}),
			smoke_paste_at: std::env::var(SMOKE_PASTE_ENV)
				.ok()
				.map(|_| std::time::Instant::now() + SMOKE_PASTE_DELAY),
			resolution: Resolution::from_settings(resolution, (frame_size[0], frame_size[1])),
			reported_resolution: resolution,
			dpi,
			reported_dpi: dpi,
			remote_dpi,
			fps: FpsMeter::new(),
			avail: egui::Vec2::ZERO,
			detached: false,
			detached_id: egui::ViewportId::from_hash_of((
				"rdp-detached",
				NEXT_VIEW_ID.fetch_add(1, Ordering::Relaxed),
			)),
			detached_fullscreen: false,
			detached_fullscreen_sent: None,
			smoke_detached: false,
		}
	}

	/// 刷新「组合键」菜单里的自定义组合键（配置加载/变更后由应用层推送）。
	pub fn set_shortcuts(&mut self, shortcuts: Vec<RdpShortcut>) {
		self.shortcuts = shortcuts;
	}

	/// 标签标题。
	pub fn title(&self) -> &str {
		&self.title
	}

	/// 只发断开请求，不等线程收尾（关窗口时用，见 `SessionManager::disconnect_all`）。
	pub fn disconnect(&self) {
		self.session.disconnect();
	}

	/// 这条会话还连着吗（连接中也算连着）。
	///
	/// 标签栏右键菜单按它决定给「连接」还是「断开」。
	#[must_use]
	pub fn is_connected(&self) -> bool {
		!matches!(self.state, ViewState::Ended { .. })
	}

	/// 就地重连（标签右键菜单的「连接」走这条）。
	///
	/// RDP 自己留着一份 `params`，不需要应用层重建；SSH 那种要解库取密码的
	/// 才得走应用层。
	pub fn reconnect_now(&mut self) {
		self.reconnect();
	}

	/// 用最新的主机 / 代理配置刷新「连接身份」字段。
	///
	/// 由应用层在主机或代理配置保存后推送（见 `DaisyApp::refresh_open_rdp_params`）。
	/// 不刷新的话，改完代理 / 账号后在标签内「重新连接」用的仍是首次建连时
	/// 缓存的 `self.params`——旧配置，代理开关等于不生效。
	///
	/// **只换连接身份**（地址 / 端口 / 账号 / 密码 / 代理 / 剪贴板开关）；
	/// 宽高与远端 DPI 是视图按分辨率设置与窗口现算的，不覆盖。
	pub(crate) fn refresh_identity(&mut self, fresh: &ConnectionParams) {
		self.params.host = fresh.host.clone();
		self.params.port = fresh.port;
		self.params.user = fresh.user.clone();
		self.params.password = fresh.password.clone();
		self.params.domain = fresh.domain.clone();
		self.params.clipboard = fresh.clipboard;
		self.params.proxy = fresh.proxy.clone();
	}

	/// 链路读数（带宽 / 帧率）。没连上返回 `None`——断开后状态栏不该再挂着
	/// 上一会话的数字。
	#[must_use]
	pub fn link_stats(&self) -> Option<LinkStats> {
		if !matches!(self.state, ViewState::Live) {
			return None;
		}
		Some(LinkStats {
			bandwidth_kbps: self.session.bandwidth_kbps(),
			fps: self.fps.rate(),
		})
	}

	/// 记一帧「真的画上屏了」。
	///
	/// 统计的是**界面收到的帧**而不是服务端发的帧：两者之间隔着容量 1 的
	/// 帧通道（满了丢旧的）和 16ms 的推帧节流，用户看到的流畅度由前者决定。
	fn count_frame(&mut self, now: std::time::Instant) {
		self.fps.record(now);
	}

	/// 断开会话。返回错误文案（正常关闭时为 `None`）。
	pub fn close(&mut self) -> Option<String> {
		self.session.disconnect();
		None
	}

	/// 标记这条会话是否是当前激活标签页：只有激活（或已独立窗口）时
	/// 才允许新帧叫醒界面，后台标签页的帧不该驱动整个窗口重绘。
	///
	/// 由 `SessionManager::paint_tabs` 每帧按活动标签页同步；不能靠
	/// 「多久没画过」推断可见性（静态桌面本来就不画）。
	pub fn set_active(&mut self, active: bool) {
		self.session.set_ui_active(active);
	}

	/// 绘制画面并处理新帧。返回本帧产生的动作（若有）。
	pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<RdpAction> {
		// 把界面上下文交给会话线程：新帧/状态/光标到达时由它叫醒重绘，
		// 静态桌面不需要每帧轮询。
		self.session.attach_ui_context(ui.ctx());
		self.session.set_ui_detached(self.detached);
		self.poll(ui.ctx());
		// 远端 DPI 只在建连时经 GCC 生效（disp 改不了会话 DPI）：期望值
		// （分辨率模式 / 像素密度）与当前会话不一致时立刻重连一次换过去。
		// 覆盖：工具栏切到/离开自动 DPI、拖动窗口到不同像素密度的显示器。
		// 连接中状态也检查：ppp 在握手期间变化时按新值重来一次。
		let desired_dpi = desired_remote_dpi(
			self.resolution.follow,
			self.resolution.compat,
			self.pixels_per_point,
		);
		if desired_dpi != self.remote_dpi && !matches!(self.state, ViewState::Ended { .. }) {
			tracing::info!(
				"[分辨率] 远端 DPI 缩放 {}% → {}%，自动重连",
				self.remote_dpi,
				desired_dpi
			);
			self.reconnect();
		}
		// 每帧重置：只有这一帧真的画了远端光标，才藏本机光标
		self.hide_local_cursor = false;
		// 放在这里而不是 `poll` 的新帧分支里：桌面静止时不再有新帧到达，
		// 挂在帧上就等于永不触发
		self.smoke_input(ui.ctx());
		self.smoke_resolution(ui.ctx());
		self.smoke_clip_files();
		self.smoke_paste();
		// 仅调试构建：待确认的大文件自动点「接收」，供无人值守测速。
		// 静态桌面没有画面帧，得自己续帧才能轮询到「待确认」状态。
		#[cfg(debug_assertions)]
		if std::env::var("DAISY_SMOKE_ACCEPT").is_ok() {
			ui.ctx()
				.request_repaint_after(std::time::Duration::from_millis(200));
			if self.session.pending_clipboard_download().is_some() {
				self.session.accept_pending_clipboard_download();
			}
		}

		// 先把断开状态抄出来：下面的分支要 &mut self，借不到 `self.state`
		let ended = match &self.state {
			ViewState::Ended {
				reason,
				acknowledged,
				ever_live,
			} => Some((reason.clone(), *acknowledged, *ever_live)),
			_ => None,
		};

		if let Some((reason, acknowledged, ever_live)) = ended {
			if acknowledged {
				if self.paint_ended(ui, &reason, ever_live) {
					self.reconnect();
				}
			} else {
				// 冻结最后一帧垫在底下：用户能看清断开前是什么样子，
				// 而不是一断就黑屏，让人以为是自己点坏了什么
				self.paint_frame(ui, false);
				if self.end_dialog(ui.ctx(), &reason, ever_live) {
					self.acknowledge_end(reason, ever_live);
				}
				// 告知框等着人点，必须持续重绘
				ui.ctx().request_repaint_after(repaint_interval());
			}
		} else if matches!(self.state, ViewState::Connecting) {
			ui.vertical_centered(|ui| {
				ui.add_space(60.0);
				ui.spinner();
				ui.add_space(8.0);
				ui.label("正在连接远程桌面…");
			});
			// 连接结果由会话线程送来，不续帧就只能等用户碰鼠标
			// （Spinner 自己也会要帧，但不该指望控件内部实现）
			ui.ctx().request_repaint_after(repaint_interval());
		} else {
			// 中央面板没有内边距：工具栏上方必须自己留出与下方一致的间距。
			// 下方与画面之间是竖向布局的 item_spacing（GAP_SM=8），这里补同样
			// 的 8，不让字段贴着标签栏分隔线、底边却悬着 8——上下缝隙不对称。
			ui.add_space(design::GAP_SM);
			self.toolbar(ui);
			self.shortcuts_dialog(ui.ctx());
			self.clipboard_banner(ui);
			self.smoke_detach();
			// 「跟随窗口」每帧按最新可用区域重算；防抖把拖动期间的
			// 连续变化吸收成一次请求。独立窗口下 `avail` 由那个窗口刷新，
			// 差一帧对 300ms 的防抖窗口没有影响
			if self.resolution.follow {
				self.queue_follow_resize();
			}
			self.flush_resolution();
			if self.detached {
				// 画面画到独立窗口，标签页里只留提示与收回入口
				self.show_detached(ui.ctx());
				self.detached_hint(ui);
			} else {
				self.paint_frame(ui, true);
			}
			// `paint_frame` 刚量出真实可用区域（首次进入时 `self.avail` 还是 0），
			// 所以紧接着补算一次跟随请求；否则首次连接会一直停在建连尺寸
			// （自动 DPI 下相当于放大 200%），直到用户点一下缩放才重绘补发。
			// 有未发请求时只续一帧到防抖到期，发完即停，不会变成持续轮询。
			if self.resolution.follow {
				self.queue_follow_resize();
			}
			if let Some((_, since)) = self.resolution.pending {
				ui.ctx()
					.request_repaint_after(RESIZE_DEBOUNCE.saturating_sub(since.elapsed()));
			}
			// 画面帧/光标/状态由会话线程主动唤醒（见 `attach_ui_context`），
			// 静止桌面不再按帧轮询——虚拟机软件渲染下那等于持续烧 CPU。
			// 剪贴板本地轮询（CLIPBOARD_POLL_INTERVAL）的心跳由会话线程每
			// 500ms 叫醒一次驱动，不在这里用 `request_repaint_after` 续帧：
			// 那种延迟回调在 egui 多跑 pass 时会被 eframe 判过期丢掉，丢一次
			// 界面就睡到下一次用户输入，表现为画面卡住 1-2 秒。
		}

		// **本机光标的最后一句话由这里说**：egui 的 `set_cursor_icon`
		// 是「本帧最后写入者赢」，而工具栏、面板边缘、窗口边框都会在
		// 画完之后再写一次。画面上必须只留远端光标，否则就是两个箭头。
		if self.hide_local_cursor {
			ui.ctx().set_cursor_icon(egui::CursorIcon::None);
		}

		self.pending.take()
	}

	/// 每帧渲染独立窗口（由 [`crate::session_mgr::SessionManager::detached_viewports`]
	/// 对所有标签页统一调用）。
	///
	/// **为什么必须脱离标签页绘制**：`ui_active` 只跑激活的那一个标签页，
	/// 而 egui 的 immediate viewport 是「本帧没画到就关掉」。用户切到别的
	/// 标签页时，弹出去的桌面会自己消失——看起来就像窗口被莫名其妙关掉了。
	///
	/// `poll` 也在这里补一次：非激活标签页没人调 `ui()`，不轮询就收不到
	/// 新帧，独立窗口会定格在切走前那一张。
	pub fn detached_pass(&mut self, ctx: &egui::Context) {
		if !self.detached {
			return;
		}
		self.poll(ctx);
		self.show_detached(ctx);
	}

	/// 把画面画到独立的系统窗口里。
	///
	/// 用 **immediate** viewport 而不是 deferred：纹理、输入、焦点都在同一个
	/// `Context` 里，不需要把帧再往另一个上下文搬一份；代价是这个窗口的绘制
	/// 在父窗口的那一帧里同步跑完——RDP 画面本来就是每 16ms 一次，无感。
	///
	/// **按钮栏不跟着搬**：独立窗口里只留纯桌面。缩放/分辨率/全屏仍在标签页
	/// 的工具栏上，另加 F11 快捷键，所以窗口里一像素界面元素都不会压住远端。
	fn show_detached(&mut self, ctx: &egui::Context) {
		// 独立窗口不受标签页可见性影响：切到别的标签页时也要靠新帧叫醒重绘
		self.session.set_ui_detached(true);
		let builder = egui::ViewportBuilder::default()
			.with_title(format!("{} — Daisy", self.title))
			.with_app_id("daisy-rdp")
			// 首开给个像样的尺寸：太小的窗口一进来就是「铺满」裁边，容易
			// 让人以为画面坏了
			.with_inner_size([1280.0, 800.0])
			.with_min_inner_size([480.0, 320.0]);
		let id = self.detached_id;
		let mut closed = false;

		ctx.show_viewport_immediate(id, builder, |ui, _class| {
			// 点窗口的 × 是「收回标签页」，不是关掉会话——会话死掉会直接
			// 断链，而用户只是不想让它占一个窗口
			if ui.ctx().input(|input| input.viewport().close_requested()) {
				closed = true;
			}
			// F11 切全屏。**不转发给远端**：这是本机窗口的事，
			// 远端收到 F11 只会平白无故进一次全屏
			if ui.input(|input| input.key_pressed(egui::Key::F11)) {
				self.detached_fullscreen = !self.detached_fullscreen;
			}
			if self.detached_fullscreen_sent != Some(self.detached_fullscreen) {
				ui.ctx()
					.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.detached_fullscreen));
				self.detached_fullscreen_sent = Some(self.detached_fullscreen);
			}

			// 底色先铺满：适应窗口档在宽高比不一致时会留黑边，
			// 不铺的话露出来的是窗口默认底色（浅色主题下很扎眼）
			let bg = design::tokens(ui.ctx()).bg_deep;
			ui.painter().rect_filled(ui.max_rect(), 0.0, bg);

			self.paint_frame(ui, true);

			// 本机光标的最后一句话要在**这个**视口里说：`set_cursor_icon`
			// 是按视口生效的，交回主窗口收尾会把主窗口的箭头一起藏掉
			if self.hide_local_cursor {
				ui.ctx().set_cursor_icon(egui::CursorIcon::None);
			}
			// 新帧由会话线程叫醒主窗口重绘，这里不再自申请每帧重绘
		});

		if closed {
			self.detach_back();
		}
		self.hide_local_cursor = false;
	}

	/// 收起独立窗口，回到标签页里显示。
	fn detach_back(&mut self) {
		self.detached = false;
		self.session.set_ui_detached(false);
		self.detached_fullscreen = false;
		// 下次再独立时重新下发一次全屏状态（窗口是新的，旧记录不作数）
		self.detached_fullscreen_sent = None;
	}

	/// 独立窗口打开时，标签页里显示的占位内容。
	fn detached_hint(&mut self, ui: &mut egui::Ui) {
		ui.vertical_centered(|ui| {
			ui.add_space(60.0);
			ui.label("画面已在独立窗口显示");
			ui.add_space(design::GAP_SM);
			if design::chip(ui, "收回标签页", false).clicked() {
				self.detach_back();
			}
			ui.add_space(design::GAP_SM);
			ui.weak("独立窗口里按 F11 切换全屏；关掉那个窗口等于收回，会话不会断");
		});
	}

	/// 无人值守钩子：出图后自动独立窗口（见 [`SMOKE_DETACH_ENV`]）。
	fn smoke_detach(&mut self) {
		if self.smoke_detached || self.detached {
			return;
		}
		if std::env::var(SMOKE_DETACH_ENV).is_err() {
			return;
		}
		// 等首帧到了再切：不然独立窗口先闪一下「等待首帧画面」
		if self.texture.is_none() {
			return;
		}
		self.smoke_detached = true;
		self.detached = true;
		tracing::info!("无人值守钩子：画面已独立到单独窗口");
	}

	/// 断开告知框。返回 `true` 表示用户确认了。
	///
	/// 用 `Modal` 而不是普通 `Window`：断线后底下那张冻结的画面还能点，
	/// 点下去就是往一条已经死掉的会话发输入。
	fn end_dialog(&self, ctx: &egui::Context, reason: &str, ever_live: bool) -> bool {
		// 键盘也算确认：断线时用户手常常还在键盘上
		if ctx.input(|input| {
			input.key_pressed(egui::Key::Enter) || input.key_pressed(egui::Key::Escape)
		}) {
			return true;
		}

		let tokens = design::tokens(ctx);
		let mut acknowledged = false;
		egui::Modal::new(egui::Id::new(("rdp-ended", &self.title))).show(ctx, |ui| {
			ui.set_width(360.0);
			ui.label(
				egui::RichText::new(Self::ended_title(ever_live))
					.size(design::FONT_LG)
					.color(tokens.text),
			);
			ui.add_space(design::GAP_SM);
			ui.label(
				egui::RichText::new(Self::reason_body(reason))
					.size(design::FONT_BASE)
					.color(tokens.text_dim),
			);
			ui.add_space(design::GAP_MD + design::GAP_SM);
			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				acknowledged = design::filled_button(ui, "确定").clicked();
			});
		});
		acknowledged
	}

	/// 记下「用户已经看过断开提示」，并让画面真的变空白。
	fn acknowledge_end(&mut self, reason: String, ever_live: bool) {
		self.state = ViewState::Ended {
			reason,
			acknowledged: true,
			ever_live,
		};
		self.drop_frames();
	}

	/// 丢掉画面与光标纹理。
	///
	/// 断开后必须丢：留着就会在重连成功之前一直露着上一条会话的桌面，
	/// 用户会以为「还连着，只是不能操作」。
	fn drop_frames(&mut self) {
		self.texture = None;
		self.cursor_image = None;
		self.cursor_sprite = None;
		self.cursor_image_key = None;
		self.cursor_hidden = false;
		self.uploaded_seq = 0;
		self.cursor_seq = 0;
	}

	/// 空白页 + 「重新连接」。
	///
	/// **不做倒计时自动重连**：断线多半是主机或网络侧的问题，自动重连只会在
	/// 界面已经用标题说明了「失败 / 断开」，正文里再重复一句「RDP 连接失败：」
	/// 只会把真正有用的原因往下挤。
	fn reason_body(reason: &str) -> &str {
		reason.strip_prefix("RDP 连接失败：").unwrap_or(reason)
	}

	/// 结束画面的标题：**「连不上」和「连上后断了」是两件事**。
	///
	/// 会话从没出过画面时，说「远程桌面已断开」会让人以为刚才那条会话被踢了；
	/// 实际是地址 / 端口 / 凭据 / 网络的问题，提示里也已经写明了原因。
	fn ended_title(ever_live: bool) -> &'static str {
		if ever_live {
			"远程桌面已断开"
		} else {
			"无法连接远程桌面"
		}
	}

	/// 对方还没恢复时反复撞墙，把日志刷满，也让人以为界面在自己乱动。
	fn paint_ended(&mut self, ui: &mut egui::Ui, reason: &str, ever_live: bool) -> bool {
		let tokens = design::tokens(ui.ctx());
		// 画面清空：整块内容区涂底部色，不残留上一条会话的任何一帧
		let rect = ui.available_rect_before_wrap();
		ui.painter().rect_filled(rect, 0.0, tokens.bg_base);

		let mut reconnect = false;
		ui.allocate_ui_with_layout(
			ui.available_size(),
			egui::Layout::top_down(egui::Align::Center),
			|ui| {
				ui.add_space((ui.available_height() * 0.32).max(24.0));
				ui.label(
					egui::RichText::new(Self::ended_title(ever_live))
						.size(design::FONT_LG)
						.color(tokens.text),
				);
				ui.add_space(design::GAP_SM);
				design::caption(ui, Self::reason_body(reason), tokens.text_muted);
				ui.add_space(design::GAP_MD + design::GAP_SM);
				reconnect = design::filled_button(ui, "重新连接").clicked();
			},
		);
		reconnect
	}

	/// 拿原参数重起一条会话。
	///
	/// 「原参数」要按**当前**分辨率先校正一次：用户可能在上一条会话里
	/// 改过尺寸，而 `self.params` 还是建连时那一份——照原样重连等于
	/// 把刚调好的分辨率丢掉。
	fn reconnect(&mut self) {
		tracing::info!("重新连接远程桌面「{}」", self.title);
		let settings = self.resolution.settings();
		// 远端 DPI 也是会话级参数（GCC）：按当前模式与像素密度重算，
		// 这样「固定 / 兼容模式 ↔ 自动 DPI」切换后的重连能带上正确的缩放。
		let remote_dpi = desired_remote_dpi(
			self.resolution.follow,
			self.resolution.compat,
			self.pixels_per_point,
		);
		if remote_dpi != self.remote_dpi {
			tracing::info!(
				"[分辨率] 远端 DPI 缩放 {}% → {}%",
				self.remote_dpi,
				remote_dpi
			);
		}
		self.remote_dpi = remote_dpi;
		self.params.dpi_scale = remote_dpi;
		match settings {
			daisy_core::model::Resolution::Fixed { width, height }
			| daisy_core::model::Resolution::FitWindowAt { width, height }
			| daisy_core::model::Resolution::FitWindowCompatAt { width, height } => {
				// 记录里存的是「界面目标」，建连要按当前倍数缩
				let start = scaled_size(
					(width, height),
					remote_zoom_percent(self.scale.mode, self.dpi),
				);
				self.params.width = start.0;
				self.params.height = start.1;
			},
			daisy_core::model::Resolution::FitWindow
			| daisy_core::model::Resolution::FitWindowCompat => {},
		}
		// 旧会话已经结束，`Drop` 里的 join 会立刻返回
		self.session = RdpSession::spawn(self.params.clone(), self.expected_cert.clone());
		// 重连同理：macOS 不启用延迟渲染（原因见上面连接处注释）。
		#[cfg(target_os = "windows")]
		self.session.set_deferred_mode(true);
		self.state = ViewState::Connecting;

		// 上一条会话的残留一概作废——尤其是纹理，否则新会话首帧到达前
		// 会先闪一下旧桌面
		self.drop_frames();
		self.last_pointer = None;
		self.wheel_accum = egui::Vec2::ZERO;
		self.remote_buttons = [false; BUTTON_SLOTS];
		self.first_frame_at = None;
		// 帧率统计跟着重来：不清零的话首个窗口会把上一条会话的帧数
		// 也算进新会话的读数里
		self.fps.reset();
		self.frame_size = [self.params.width, self.params.height];
		self.resolution = Resolution::from_settings(settings, self.frame_size.into());
		self.reported_resolution = settings;
		self.warned_no_remote_clip = false;
		self.user_tried_remote_copy = false;
		self.copy_attempt_at = None;
		self.pushed_file_change_count = None;
		self.pushed_file_paths = None;
	}

	/// 画面工具栏（单行）：画面缩放方式、远端分辨率、内容放大倍数与独立窗口。
	///
	/// 缩放方式改动先落到本视图（立刻有视觉反馈），再上报给应用层落库；
	/// 分辨率 / DPI 在末尾统一比较「上次上报过的值」落库。
	///
	/// **显示通道没就绪时分辨率相关控件置灰**，并在后面写明原因——否则
	/// 用户点下去只会得到「没反应」，而真正的原因（服务端不支持 disp）
	/// 藏在日志里。
	/// 「组合键」下拉菜单：内置 Ctrl+Alt+Delete，以及用户自定义的组合键。
	///
	/// 远端的安全注意序列只能从这里显式发送；物理键盘上的
	/// Ctrl+Alt+Delete 只作用本机、不透传到远端（见
	/// [`is_secure_attention_key`]）。
	fn shortcuts_menu(&mut self, ui: &mut egui::Ui) {
		let shortcuts = self.shortcuts.clone();
		let mut send_sas = false;
		let mut chosen: Option<String> = None;
		let mut open_dialog = false;
		design::select_field(
			ui,
			design::SelectField {
				id_salt: "rdp-shortcuts",
				label: None,
				value: "组合键",
				tooltip: Some("向当前远端发送 Ctrl+Alt+Delete 或自定义组合键"),
				menu_width: SHORTCUT_MENU_WIDTH,
				menu_height: SHORTCUT_MENU_HEIGHT,
				width: None,
			},
			|ui| {
				ui.spacing_mut().item_spacing.y = 2.0;
				if design::menu_option(ui, "Ctrl+Alt+Delete", Some("本层"), false).clicked() {
					send_sas = true;
				}
				if !shortcuts.is_empty() {
					ui.separator();
					for shortcut in &shortcuts {
						let name = shortcut.name.trim();
						let keys = shortcut.keys.trim();
						let label = if name.is_empty() { keys } else { name };
						let tag = if name.is_empty() { None } else { Some(keys) };
						if design::menu_option(ui, label, tag, false).clicked() {
							chosen = Some(shortcut.keys.clone());
						}
					}
				}
				ui.separator();
				if design::menu_option(ui, "自定义组合键…", None, false).clicked() {
					open_dialog = true;
				}
			},
		);
		if send_sas {
			self.send_secure_attention();
		}
		if let Some(spec) = chosen {
			self.send_custom_shortcut(&spec);
		}
		if open_dialog {
			self.shortcuts_open = true;
			self.shortcut_error = None;
		}
	}

	/// 向当前直连远端发送安全注意序列（Ctrl+Alt+Delete）。
	///
	/// 只发本层的按键扫描码：这是 RDP 客户端的标准做法。嵌套远程时它只会
	/// 触发当前这一层的安全界面；要作用到下一层需使用自定义组合键
	/// （例如透传 `Ctrl+Alt+End` 给内层 RDP 客户端）。
	fn send_secure_attention(&mut self) {
		let keys = [RdpKey::ControlLeft, RdpKey::AltLeft, RdpKey::Delete];
		self.send_remote_chord("Ctrl+Alt+Delete", &keys);
	}

	/// 解析并发送一条自定义组合键文本（如 `Ctrl+Alt+End`）。
	fn send_custom_shortcut(&mut self, spec: &str) {
		match parse_chord(spec) {
			Ok(keys) => {
				let label = spec.trim().to_string();
				self.send_remote_chord(&label, &keys);
			},
			Err(error) => {
				self.notify(format!("组合键「{spec}」无法解析：{error}"), true);
			},
		}
	}

	/// 把一串组合键交给会话线程按节拍注入，并给出日志与提示。
	fn send_remote_chord(&mut self, label: &str, keys: &[RdpKey]) {
		let events = chord_events(keys);
		if events.is_empty() {
			return;
		}
		tracing::info!("[组合键] 菜单发送 {label}");
		self.session.send_chord(label, events);
		self.notify(format!("已发送 {label}"), false);
	}

	/// 自定义组合键管理对话框（从「组合键」菜单打开）。
	fn shortcuts_dialog(&mut self, ctx: &egui::Context) {
		if !self.shortcuts_open {
			return;
		}
		let mut open = true;
		super::dialog(ctx, "自定义组合键", [440.0, 470.0], &mut open, |ui| {
			self.shortcuts_dialog_contents(ui);
		});
		self.shortcuts_open = open;
	}

	/// 自定义组合键对话框内容：新增表单 + 已有列表。
	fn shortcuts_dialog_contents(&mut self, ui: &mut egui::Ui) {
		let tokens = design::tokens(ui.ctx());
		ui.spacing_mut().item_spacing.y = 0.0;
		ui.add(
			egui::Label::new(
				egui::RichText::new(
					"点击「组合键」菜单里的条目即可把组合发送给当前远端。\n键名可用：Ctrl / Alt / Shift / Win、A-Z、0-9、F1-F24、Tab、Esc、Enter、Del、Insert、Home、End、PageUp、PageDown、方向键，用 + 连接。",
				)
				.size(design::FONT_XS)
				.color(tokens.text_muted),
			)
			.wrap()
			.selectable(false),
		);
		ui.add_space(10.0);

		// ---- 新增表单 ----
		egui::Frame::NONE
			.fill(tokens.bg_base)
			.stroke(egui::Stroke::new(0.5, tokens.border_soft))
			.corner_radius(design::RADIUS_LG as f32)
			.inner_margin(egui::Margin::symmetric(12, 12))
			.show(ui, |ui| {
				ui.spacing_mut().item_spacing.y = 0.0;
				combo_row_label(ui, "名称", &tokens);
				ui.add_space(4.0);
				let width = ui.available_width();
				super::text_row_width(
					ui,
					width,
					egui::TextEdit::singleline(&mut self.new_shortcut_name)
						.hint_text("可留空，直接显示组合键"),
				);
				ui.add_space(8.0);
				combo_row_label(ui, "组合键", &tokens);
				ui.add_space(4.0);
				super::text_row_width(
					ui,
					width,
					egui::TextEdit::singleline(&mut self.new_shortcut_keys)
						.hint_text("例如：Ctrl+Alt+End 或 Ctrl+Shift+Esc"),
				);
				if let Some(error) = &self.shortcut_error {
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
				ui.add_space(10.0);
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if design::filled_button(ui, "添加").clicked() {
						self.add_shortcut_from_form();
					}
				});
			});

		ui.add_space(14.0);
		ui.horizontal(|ui| {
			ui.spacing_mut().item_spacing.x = 6.0;
			ui.add(
				egui::Label::new(
					egui::RichText::new("已有组合键")
						.size(design::FONT_BASE)
						.color(tokens.text)
						.strong(),
				)
				.selectable(false),
			);
			if !self.shortcuts.is_empty() {
				design::caption(
					ui,
					format!("{} 条", self.shortcuts.len()),
					tokens.text_muted,
				);
			}
		});
		ui.add_space(8.0);

		let shortcuts = self.shortcuts.clone();
		if shortcuts.is_empty() {
			egui::Frame::NONE
				.fill(tokens.bg_base)
				.stroke(egui::Stroke::new(0.5, tokens.border_soft))
				.corner_radius(design::RADIUS_LG as f32)
				.inner_margin(egui::Margin::symmetric(12, 10))
				.show(ui, |ui| {
					ui.add(
						egui::Label::new(
							egui::RichText::new("还没有自定义组合键，填写上方表单即可添加")
								.size(design::FONT_XS)
								.color(tokens.text_faint),
						)
						.selectable(false),
					);
				});
		} else {
			let mut remove: Option<usize> = None;
			egui::ScrollArea::vertical()
				.max_height(SHORTCUT_LIST_HEIGHT)
				.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
				.show(ui, |ui| {
					ui.spacing_mut().item_spacing.y = 6.0;
					for (index, shortcut) in shortcuts.iter().enumerate() {
						egui::Frame::NONE
							.fill(tokens.bg_base)
							.stroke(egui::Stroke::new(0.5, tokens.border_soft))
							.corner_radius(design::RADIUS_LG as f32)
							.inner_margin(egui::Margin::symmetric(12, 7))
							.show(ui, |ui| {
								ui.horizontal(|ui| {
									ui.vertical(|ui| {
										ui.spacing_mut().item_spacing.y = 2.0;
										let name = shortcut.name.trim();
										let title = if name.is_empty() {
											shortcut.keys.trim()
										} else {
											name
										};
										ui.add(
											egui::Label::new(
												egui::RichText::new(title)
													.size(design::FONT_BASE)
													.color(tokens.text),
											)
											.selectable(false),
										);
										if !name.is_empty() {
											ui.add(
												egui::Label::new(
													egui::RichText::new(shortcut.keys.trim())
														.size(design::FONT_XS)
														.color(tokens.text_muted),
												)
												.selectable(false),
											);
										}
									});
									ui.with_layout(
										egui::Layout::right_to_left(egui::Align::Center),
										|ui| {
											if design::danger_button(ui, "删除").clicked() {
												remove = Some(index);
											}
										},
									);
								});
							});
					}
				});
			if let Some(index) = remove {
				self.shortcuts.remove(index);
				self.shortcut_error = None;
				self.shortcuts_commit();
			}
		}
	}

	/// 校验并加入表单里的组合键；成功后清空输入并写回配置。
	fn add_shortcut_from_form(&mut self) {
		let keys = self.new_shortcut_keys.trim().to_string();
		let name = self.new_shortcut_name.trim().to_string();
		let parsed = match parse_chord(&keys) {
			Ok(parsed) => parsed,
			Err(error) => {
				self.shortcut_error = Some(error);
				return;
			},
		};
		let duplicate = self
			.shortcuts
			.iter()
			.any(|shortcut| parse_chord(&shortcut.keys).is_ok_and(|existing| existing == parsed));
		if duplicate {
			self.shortcut_error = Some("该组合键已经在列表里了".to_string());
			return;
		}
		self.shortcuts.push(RdpShortcut { name, keys });
		self.new_shortcut_name.clear();
		self.new_shortcut_keys.clear();
		self.shortcut_error = None;
		self.shortcuts_commit();
	}

	/// 把当前组合键列表交给应用层写回配置。
	fn shortcuts_commit(&mut self) {
		let shortcuts = self.shortcuts.clone();
		self.pending = Some(RdpAction::ShortcutsChanged { shortcuts });
	}

	/// 画面工具栏（单行）：画面缩放方式、远端分辨率、内容放大倍数与独立窗口。
	///
	/// 缩放方式改动先落到本视图（立刻有视觉反馈），再上报给应用层落库；
	/// 分辨率 / DPI 在末尾统一比较「上次上报过的值」落库。
	///
	/// **显示通道没就绪时分辨率相关控件置灰**，并在后面写明原因——否则
	/// 用户点下去只会得到「没反应」，而真正的原因（服务端不支持 disp）
	/// 藏在日志里。
	///
	/// 左侧三个设置统一用 [`design::select_field`] 一体化字段：小字标签
	/// （缩放 / 分辨率 / 放大）+ 当前值 + 箭头，点击弹出菜单。
	fn toolbar(&mut self, ui: &mut egui::Ui) {
		let ready = self.resolution.ready;
		let mut scale_changed = false;

		ui.horizontal(|ui| {
			ui.spacing_mut().item_spacing.x = design::GAP_SM;

			// ---- 画面缩放方式 ----
			// 用下拉替代原来并排的四个胶囊：节省一大截宽度，整条工具栏
			// 才能和分辨率 / 放大倍数放进同一行。
			let mode_label = SCALE_MODES
				.iter()
				.find(|(mode, _)| *mode == self.scale.mode)
				.map_or("适应窗口", |(_, label)| *label);
			design::select_field(
				ui,
				design::SelectField {
					id_salt: "rdp-scale-mode",
					label: Some("缩放"),
					value: mode_label,
					tooltip: Some("画面缩放方式：适应窗口 / 铺满 / 原始大小 / 自定义"),
					menu_width: design::SELECT_MENU_WIDTH,
					menu_height: RESOLUTION_MENU_HEIGHT,
					width: None,
				},
				|ui| {
					ui.spacing_mut().item_spacing.y = 2.0;
					for (mode, label) in SCALE_MODES {
						let selected = self.scale.mode == mode;
						// 点了当前档不算改动——否则每帧都会去写库
						if design::menu_option(ui, label, None, selected).clicked() && !selected {
							let before = remote_zoom_percent(self.scale.mode, self.dpi);
							self.scale.mode = mode;
							scale_changed = true;
							// 适应窗口/铺满 ↔ 原始大小/自定义 会改变「放大」是否折算
							// 远端分辨率，重新发一次当前分辨率目标
							if remote_zoom_percent(self.scale.mode, self.dpi) != before {
								self.resolution.last_sent = None;
								if self.resolution.follow {
									self.queue_follow_resize();
								} else {
									let target =
										self.resolution.preset.unwrap_or(self.resolution.custom);
									self.resolution.want(target);
								}
							}
						}
					}
				},
			);

			if self.scale.mode == ScaleMode::Custom {
				ui.add_space(design::GAP_XS);
				// 模型里 `factor` 是倍率（0.25–4.0 = 25%–400%），
				// 界面按百分比展示，别把 1.5 显示成「1.50 %」。
				let mut percent = self.scale.factor * 100.0;
				// egui 0.36 的 Slider 没有 `width`，宽度由 `spacing.slider_width` 决定
				let response = ui.add(
					egui::Slider::new(
						&mut percent,
						MIN_SCALE_FACTOR * 100.0..=MAX_SCALE_FACTOR * 100.0,
					)
					.suffix("%")
					.integer(),
				);
				if response.changed() {
					self.scale.factor = percent / 100.0;
					// 拖动过程每一帧都是 changed；只在松手时落库，
					// 否则加密库写入会被每秒几十次
					scale_changed = response.drag_stopped();
				}
			}

			// ---- 远端分辨率 ----
			let custom_resolution = !self.resolution.follow && self.resolution.preset.is_none();
			let resolution_tip = if custom_resolution {
				"远端桌面分辨率：当前为自定义像素尺寸，可在字段右侧直接输入宽 × 高"
			} else if self.resolution.follow && self.resolution.compat {
				"自动（兼容模式）：按窗口逻辑尺寸请求远端分辨率，再放大铺满窗口。\
				 兼容不兑现 DPI 缩放的旧版 Windows / Server（略软但字不会变小）"
			} else {
				"自动（适应本机 DPI）：按窗口物理像素请求远端分辨率，并让远端按本机 \
				 DPI 缩放渲染（Retina 上 200%），画面逐像素清晰。需要 Windows 10/11；\
				 旧版服务器若显示过小请改用兼容模式"
			};
			ui.add_enabled_ui(ready, |ui| {
				// 自动 DPI 优先：选中它时按窗口尺寸自动算远端分辨率，
				// 预设保持不动，用户切回来还是原来那档
				let label = if self.resolution.follow {
					if self.resolution.compat {
						"自动（兼容）".to_string()
					} else {
						"自动 DPI".to_string()
					}
				} else {
					match self.resolution.preset {
						Some((width, height)) => format!("{width}×{height}"),
						None => {
							format!("{}×{}", self.resolution.custom.0, self.resolution.custom.1)
						},
					}
				};
				design::select_field(
					ui,
					design::SelectField {
						id_salt: "rdp-resolution",
						label: Some("分辨率"),
						value: &label,
						tooltip: Some(resolution_tip),
						menu_width: design::SELECT_MENU_WIDE_WIDTH,
						menu_height: RESOLUTION_MENU_HEIGHT,
						width: None,
					},
					|ui| {
						ui.spacing_mut().item_spacing.y = 2.0;
						let auto_dpi_selected = self.resolution.follow && !self.resolution.compat;
						if design::menu_option(ui, "自动（适应本机 DPI）", None, auto_dpi_selected)
							.clicked() && !auto_dpi_selected
						{
							self.resolution.follow = true;
							self.resolution.compat = false;
							self.resolution.preset = None;
							self.resolution.error = None;
							// 立刻算一次，不用等下一帧的可用区域；若远端 DPI
							// 需要改变，下一帧开头会自动重连（见 `ui`）
							self.queue_follow_resize();
						}
						let compat_selected = self.resolution.follow && self.resolution.compat;
						if design::menu_option(ui, "自动（兼容模式）", None, compat_selected)
							.clicked() && !compat_selected
						{
							self.resolution.follow = true;
							self.resolution.compat = true;
							self.resolution.preset = None;
							self.resolution.error = None;
							self.queue_follow_resize();
						}
						for (size, name, ratio) in RESOLUTION_PRESETS {
							let selected =
								!self.resolution.follow && self.resolution.preset == Some(size);
							if design::menu_option(ui, name, Some(ratio), selected).clicked() {
								self.resolution.follow = false;
								self.resolution.compat = false;
								self.resolution.preset = Some(size);
								self.resolution.error = None;
								self.resolution.want(size);
							}
						}
						ui.separator();
						let custom_selected =
							!self.resolution.follow && self.resolution.preset.is_none();
						if design::menu_option(ui, "自定义", None, custom_selected).clicked() {
							self.resolution.follow = false;
							self.resolution.compat = false;
							self.resolution.preset = None;
							self.resolution.error = None;
							self.resolution.want(self.resolution.custom);
						}
					},
				);

				// 自定义档才露数字框，省得工具栏永远占着一块
				if custom_resolution {
					ui.add_space(design::GAP_XS);
					let mut width = self.resolution.custom.0;
					let mut height = self.resolution.custom.1;
					let range = RESOLUTION_MIN..=RESOLUTION_MAX;
					let width_box = ui.add(
						egui::DragValue::new(&mut width)
							.range(range.clone())
							.speed(8.0),
					);
					ui.label("×");
					let height_box =
						ui.add(egui::DragValue::new(&mut height).range(range).speed(8.0));
					if width_box.changed() || height_box.changed() {
						self.resolution.custom = (width, height);
						// 拖数字框时每帧都变，只在松手时入队，避免一次拖动
						// 排出几十个分辨率请求
						if ui.ctx().input(|input| input.pointer.any_released()) {
							self.resolution.want((width, height));
						}
					}
				}
			});

			// ---- 内容放大倍数 ----
			ui.add_enabled_ui(ready, |ui| {
				let dpi_label = format!("{}%", self.dpi);
				design::select_field(
					ui,
					design::SelectField {
						id_salt: "rdp-dpi",
						label: Some("放大"),
						value: &dpi_label,
						tooltip: Some(
							"内容放大倍数：适应窗口/铺满时远端按 1/倍数 渲染后铺满窗口；\
							 原始大小/自定义时保持远端分辨率，本机按倍数放大画面",
						),
						menu_width: design::SELECT_MENU_WIDTH,
						menu_height: RESOLUTION_MENU_HEIGHT,
						width: None,
					},
					|ui| {
						ui.spacing_mut().item_spacing.y = 2.0;
						for value in DPI_OPTIONS {
							let text = format!("{value}%");
							if design::menu_option(ui, &text, None, self.dpi == value).clicked()
								&& self.dpi != value
							{
								let before = remote_zoom_percent(self.scale.mode, self.dpi);
								self.dpi = value;
								let after = remote_zoom_percent(self.scale.mode, self.dpi);
								// 只有「倍数折算远端分辨率」的模式才需要重发尺寸；
								// 原始大小/自定义只改本机显示大小，远端分辨率不动。
								if before != after {
									self.resolution.last_sent = None;
									if self.resolution.follow {
										self.queue_follow_resize();
									} else {
										let target = self
											.resolution
											.preset
											.unwrap_or(self.resolution.custom);
										self.resolution.want(target);
									}
								}
								self.notify(format!("已放大到 {value}%"), false);
							}
						}
					},
				);
			});

			match (&self.resolution.error, ready) {
				(Some(reason), _) => {
					ui.add_space(design::GAP_SM);
					let danger = design::tokens(ui.ctx()).danger;
					ui.add(
						egui::Label::new(
							egui::RichText::new(reason.as_str())
								.size(design::FONT_XS)
								.color(danger),
						)
						.truncate(),
					)
					.on_hover_text(reason.as_str());
				},
				(None, false) => {
					ui.add_space(design::GAP_SM);
					design::toolbar_label(ui, "等待显示通道")
						.on_hover_text("等待服务端建立显示通道");
				},
				(None, true) => {},
			}

			// 独立窗口 / 全屏：靠右摆放，与左侧画面设置拉开距离
			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				ui.spacing_mut().item_spacing.x = design::GAP_XS;
				let detach_label = if self.detached {
					"收回标签页"
				} else {
					"独立窗口"
				};
				if design::chip(ui, detach_label, self.detached).clicked() {
					if self.detached {
						self.detach_back();
					} else {
						self.detached = true;
					}
				}
				if self.detached {
					let fullscreen_label = if self.detached_fullscreen {
						"退出全屏"
					} else {
						"全屏"
					};
					if design::chip(ui, fullscreen_label, self.detached_fullscreen).clicked() {
						self.detached_fullscreen = !self.detached_fullscreen;
					}
				}
				self.shortcuts_menu(ui);
			});
		});

		if scale_changed {
			tracing::info!(
				"缩放改为 {:?}（{:.0}%）",
				self.scale.mode,
				self.scale.factor * 100.0
			);
			self.pending = Some(RdpAction::ScaleChanged {
				host_id: self.host_id,
				scale: self.scale,
			});
		}

		// 只要「选择」和**上次上报过的**不一样就落库——跟随窗口、预设、
		// 自定义三条路都汇到这里，逐个分支记 `changed` 迟早会漏一个。
		//
		// 和「上一帧的值」比不行：`pending` 是单槽，同一帧里若已有别的动作
		// （比如证书待入库），这次选择就再也对不上、永远丢掉了。
		let current = self.resolution.settings();
		if current != self.reported_resolution && self.pending.is_none() {
			self.reported_resolution = current;
			tracing::info!("[分辨率] 记住这次选择：{current}");
			self.pending = Some(RdpAction::ResolutionChanged {
				host_id: self.host_id,
				resolution: current,
			});
		}

		// DPI 同理：选了就记住，下次连接直接生效
		if self.dpi != self.reported_dpi && self.pending.is_none() {
			self.reported_dpi = self.dpi;
			tracing::info!("[分辨率] 记住 DPI 缩放：{}%", self.dpi);
			self.pending = Some(RdpAction::DpiChanged {
				host_id: self.host_id,
				dpi: self.dpi,
			});
		}
	}

	/// 把「跟随窗口」的目标尺寸算出来并入队。
	fn queue_follow_resize(&mut self) {
		if self.avail.x < 1.0 || self.avail.y < 1.0 {
			return;
		}
		// 自动 DPI（远端 200%）：按窗口物理像素请求 → 逐设备像素 1:1；
		// 兼容模式（远端 100%）：按逻辑点请求，本机放大（旧行为）。
		let target = follow_target(
			self.avail,
			follow_scale(self.remote_dpi, self.pixels_per_point),
		);
		tracing::debug!(
			"[分辨率] 跟随目标：avail={}×{}（ppp={}，远端 DPI {}%）→ {}×{}",
			self.avail.x,
			self.avail.y,
			self.pixels_per_point,
			self.remote_dpi,
			target.0,
			target.1
		);
		self.resolution.want(target);
	}

	/// 防抖到点就真的发出去。
	fn flush_resolution(&mut self) {
		let Some(size) = self.resolution.take_ready_request() else {
			return;
		};
		self.resolution.error = None;
		// 「放大」在适应窗口 / 铺满下折算远端分辨率：请求给远端的桌面按
		// 倍数缩小，再由绘制层放大铺满画布。原始大小 / 自定义保持实际
		// 分辨率，放大只作用于本机绘制尺寸。
		let scaled = scaled_size(size, remote_zoom_percent(self.scale.mode, self.dpi));
		tracing::info!(
			"[分辨率] 请求远端 {}×{}（内容放大 {}%，远端 DPI {}%）",
			scaled.0,
			scaled.1,
			self.dpi,
			self.remote_dpi
		);
		self.session.resize(scaled.0, scaled.1, self.remote_dpi);
	}

	fn poll(&mut self, ctx: &egui::Context) {
		// 缩放比例要跟着窗口所在显示器走：拖到外接非 Retina 屏应回到 100%
		self.pixels_per_point = ctx.pixels_per_point();
		for status in self.session.drain_statuses() {
			match status {
				RdpStatus::Connected { width, height } => {
					self.set_frame_size([width, height]);
					// 只把状态从「连接中」推进到「有画面」——首帧可能还没到，
					// `paint` 里纹理为空时会自己退化成提示文案
					if matches!(self.state, ViewState::Connecting) {
						self.state = ViewState::Live;
					}
				},
				RdpStatus::Ended(reason) => {
					// 只弹浮层的话事后查不到原因，这里留一条
					tracing::warn!("RDP 会话「{}」结束：{reason}", self.title);
					let acknowledged = std::env::var(SMOKE_ACK_ENV).is_ok();
					if acknowledged {
						tracing::info!("无人值守断开钩子：直接进入「已确认」画面");
					}
					let ever_live = self.first_frame_at.is_some();
					self.state = ViewState::Ended {
						reason,
						acknowledged,
						ever_live,
					};
					if acknowledged {
						self.drop_frames();
					}
				},
				RdpStatus::DisplayReady => {
					tracing::info!("[分辨率] disp 通道就绪，分辨率控件已启用");
					self.resolution.ready = true;
					self.resolution.error = None;
					// 「跟随窗口」的第一次请求几乎必然早于通道就绪（界面一出来
					// 就排队了），失败之后 `last_sent` 仍记着那个尺寸，
					// 之后每帧的 `want` 都被当成「重复请求」丢掉——桌面于是
					// 永远停在连接时的尺寸，工具栏还挂着一条报错。
					// 清掉它，让下一帧按真实可用区域重算重发。
					if self.resolution.follow {
						self.resolution.last_sent = None;
					}
				},
				RdpStatus::ResizeFailed(reason) => {
					tracing::warn!("[分辨率] 调整失败：{reason}");
					// 不回退 `last_sent`：失败可能是临时的（通道刚断），
					// 保留它才能让用户再点同一个尺寸时触发重试
					self.resolution.error = Some(reason);
				},
				RdpStatus::CertificateFirstSeen {
					host,
					port,
					fingerprint,
					subject,
					issuer,
				} => {
					// 记在视图里：这个标签页内重连直接算「一致」，不再重复提示
					tracing::info!(
						"[证书] 首个指纹待入库：{}:{} {}",
						host,
						port,
						daisy_rdp::format_fingerprint(&fingerprint)
					);
					self.expected_cert = Some(fingerprint.clone());
					self.pending = Some(RdpAction::TrustCertificate {
						host,
						port,
						fingerprint,
						subject,
						issuer,
					});
				},
			}
		}

		// 取走最新画面更新（整屏或脏矩形）并立刻上传；脏矩形只传那一小块
		if let Some(update) = self.session.take_frame() {
			let now = std::time::Instant::now();
			self.upload_update(ctx, update);
			// 帧率按「被画上屏的帧」算，所以记账点在取到帧之后、
			// 而不是在服务的推帧处
			self.count_frame(now);
			if matches!(self.state, ViewState::Connecting) {
				self.state = ViewState::Live;
			}
			self.first_frame_at.get_or_insert(now);
		}

		// 光标：形状或显隐变了才来；`None` 表示服务端要求隐藏
		if let Some((seq, cursor)) = self.session.take_cursor() {
			self.upload_cursor(seq, cursor.as_ref());
		}

		// ---- 剪贴板自动双向同步 ----
		//
		// 真实远程桌面客户端的行为是「一端复制，另一端立刻能用」，
		// 不需要用户按任何快捷键。所以这里无条件接下远端内容，
		// 并按固定间隔把本地剪贴板的变化推给远端。
		//
		// `last_synced` 是防回环的关键：远端推来的写进本地剪贴板后，
		// 本地轮询会又读到同一段——不记住就会推回去，来回乒乓。
		if let Some(text) = self.session.take_remote_clipboard()
			&& text != self.last_synced
		{
			// 空壳/控制字符回波不写本机剪贴板（见 `worth_syncing`）。
			// 这不是丢数据：那种「内容」没有任何可粘贴的意义，写进去只会
			// 悄悄覆盖用户本来的剪贴板。
			if !worth_syncing(&text) {
				tracing::info!(
					"[剪贴板] 远端回波是空壳（{} 字符，{:?}），不写本机剪贴板",
					text.chars().count(),
					text
				);
				self.last_synced = text;
			} else {
				tracing::info!(
					"[剪贴板] 收到远端内容 {} 字，写进本地",
					text.chars().count()
				);
				self.last_synced = text.clone();
				match arboard::Clipboard::new()
					.and_then(|mut clipboard| clipboard.set_text(text.clone()))
				{
					Ok(()) => self.notify(format!("已复制 {} 字", text.chars().count()), false),
					Err(error) => tracing::info!("[剪贴板] 写系统剪贴板失败：{error}"),
				}
			}
		}

		// ---- 远端文件的剪贴板（S10）----
		//
		// 字节先落到**系统缓存**里再挂剪贴板：RDP 的文件通道只能按字节取，
		// 没有「先给个链接、要用再拉」的机制，所以数据总得落盘一次。
		// 但落点是缓存而不是「下载」——远端按一次 Ctrl+C 就往用户目录里
		// 堆文件，是用户明确反馈过的问题（2026-11-17）。
		// Finder 里 Cmd+V 仍然是把这份文件复制到他选定的目录。
		if let Some(error) = self.session.take_download_error() {
			tracing::warn!("[剪贴板] 远端文件剪贴板失败：{error}");
			self.notify("文件接收失败，详见日志".to_string(), true);
		}

		// 非延迟路径（macOS）是「下完才挂剪贴板」，进度直接画在横幅上
		// （见 `clipboard_banner`），不另弹 toast——大文件要下很久，
		// 一闪而过的提示等于没提示。

		// 延迟渲染（Windows）：远端复制时只拿到清单，0 字节传输。把清单
		// 挂成 OLE 延迟渲染剪贴板；真正的文件字节等用户粘贴、IStream::Read
		// 时才通过 ChunkSource 拉取——与 mstsc 行为一致。
		#[cfg(target_os = "windows")]
		if let Some(manifest) = self.session.take_remote_manifest() {
			let source = ClipboardChunkSource {
				clipboard: self.session.clipboard_handle(),
			};
			let names: Vec<String> = manifest.iter().map(|m| m.name.clone()).collect();
			match crate::deferred_clipboard_win::install_deferred(
				manifest,
				std::sync::Arc::new(source),
			) {
				Ok(()) => {
					let hint = copied_hint(&names);
					self.notify(hint, false);
				},
				Err(error) => {
					// 降级：清单已被取走，这批文件拿不回来了。关掉延迟模式，
					// 让下次远端复制走「复制即全量下载」兜底，用户重试即可。
					tracing::warn!("[剪贴板] 挂延迟渲染剪贴板失败：{error}");
					self.session.set_deferred_mode(false);
					self.notify("剪贴板失败，请在远端重新复制一次".to_string(), true);
				},
			}
		}
		// macOS：File Promise 只对「拖放」生效，Finder 粘贴不认（见连接处注释），
		// 因此 mac 上不再启用延迟模式，`take_remote_manifest` 永远拿不到清单，
		// 这个分支当前不会执行。代码保留以便将来接虚拟文件系统（FUSE）再启用。
		#[cfg(target_os = "macos")]
		if let Some(manifest) = self.session.take_remote_manifest() {
			struct MacChunkSource {
				clipboard: std::sync::Arc<daisy_rdp::Clipboard>,
			}
			impl crate::deferred_clipboard_mac::ChunkSource for MacChunkSource {
				fn read(&self, index: u32, offset: u64, len: u32) -> Result<Vec<u8>, String> {
					self.clipboard.read_chunk(index, offset, len)
				}
			}
			let names: Vec<String> = manifest.iter().map(|m| m.name.clone()).collect();
			let source = MacChunkSource {
				clipboard: self.session.clipboard_handle(),
			};
			match crate::deferred_clipboard_mac::install_deferred(
				manifest,
				std::sync::Arc::new(source),
			) {
				Ok(_) => {
					let hint = copied_hint(&names);
					self.notify(hint, false);
				},
				Err(error) => {
					tracing::warn!("[剪贴板] 挂 File Promise 失败：{error}");
					self.session.set_deferred_mode(false);
					self.notify("剪贴板失败，请在远端重新复制一次".to_string(), true);
				},
			}
		}
		// 其它平台（Linux 等）暂无延迟渲染实现，清单取走丢弃，走旧全量下载路径。
		#[cfg(not(any(target_os = "windows", target_os = "macos")))]
		let _ = self.session.take_remote_manifest();

		if let Some(files) = self.session.take_remote_files() {
			// 每批一个子目录：跨批不会互相顶出 ` (1)`，文件名保持远端原名。
			// 旧批次直接清掉——剪贴板同一时刻只有一批能粘。
			let root = staging_root();
			clear_staging(&root);
			let dir = root.join(batch_dir_name());

			let mut saved = Vec::new();
			let mut failed = 0;
			for file in &files {
				match save_for_clipboard(&dir, &file.name, &file.data) {
					Ok(path) => saved.push(path),
					Err(error) => {
						failed += 1;
						tracing::warn!("[剪贴板] 远端文件落盘失败「{}」：{error}", file.name);
					},
				}
			}
			if saved.is_empty() {
				self.notify("文件接收失败，详见日志".to_string(), true);
			} else {
				// 挂上剪贴板：Finder 粘贴的就是这几个文件。
				// 记下 changeCount——轮询会看到这批文件，用它认出是自己写的。
				// 写失败（拿不到 changeCount）时**也不补路径判重**：
				// 那时本地剪贴板根本没变，轮询读到的仍是用户原来那份，
				// 不该被当成「已同步」而丢掉。
				let clipped =
					crate::pasteboard_files::put_files(&saved).is_some_and(|change_count| {
						self.pushed_file_change_count = Some(change_count);
						// 同时记路径集合：Windows 全局序号判重会被 rdpclip 的
						// 持续同步冲掉，靠路径认出「这批是我刚写的」才稳。
						self.pushed_file_paths = Some(saved.clone());
						true
					});
				let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
				// 落盘成功但挂不上剪贴板时必须说清楚：用户会去 Finder 里
				// 按 Cmd+V，只听到一声 beep，完全不知道文件其实在缓存里。
				let message = if clipped {
					copied_hint(&names)
				} else {
					// 这一条必须保留路径——否则用户不知道该去哪儿拿文件。
					format!("未挂上剪贴板，文件在 {}", dir.display())
				};
				self.notify(message, !clipped);
			}
			if failed > 0 {
				self.notify(format!("{failed} 个文件接收失败，详见日志"), true);
			}
		}

		// 「远端 → 本地」不可用时必须说出来。
		//
		// 这个方向完全由服务端主导：只有远端剪贴板变了，服务端才会主动
		// 广播 `CB_FORMAT_LIST`。客户端没法主动拉——它连远端有哪些格式
		// 都不知道。实测服务端不广播时，**两个方向的表现都是「没反应」**，
		// 从外面看一模一样，用户只会以为软件坏了。
		//
		// 但**必须等用户真的复制过才提示**：服务端在远端没动过剪贴板时
		// 本来就不广播，无条件提示就是第 5 轮那种必然误报的坑。
		//
		// 按**根因**给不同的说法，笼统说「没反应」对用户毫无帮助：
		// 本会话从未开嗓 → 补报后再请用户复制一次；
		// 已开嗓但仍没广播 / 广播了但没数据 → 说清是哪一环。
		let copy_timed_out = self.user_tried_remote_copy
			&& !self.warned_no_remote_clip
			&& self
				.copy_attempt_at
				.is_some_and(|at| at.elapsed() >= COPY_WARN_DELAY);

		// 情况一：**本会话一条格式列表都没上报过** → 远端 rdpclip 不会开始
		// 监听，复制注定收不到。这正是 2026-11-13 当晚用户报的那一种：
		// 本机剪贴板是空的 / 只有一张截图，轮询「没有东西可报」，链路从头哑到尾。
		//
		// 不去让用户重连，而是**就地补报一条空文本**（开嗓），再请用户
		// 复制一次。补报之后 `announced` 会变真，下一轮判定的就是真实原因。
		if copy_timed_out && !self.session.clipboard_announced() {
			self.session.arm_clipboard();
			// 清掉这次尝试的计时：等用户真的再复制一次才重新判定，
			// 否则下一帧就会掉进下面的分支，立刻再弹一条自相矛盾的提示。
			self.copy_attempt_at = None;
			tracing::warn!(
				"[剪贴板] 远端复制没传过来：本会话还没有上报过剪贴板（远端因此不会开始监听），已自动补报一次"
			);
			self.notify("剪贴板未就绪，请回远端再复制一次".to_string(), true);
		} else if copy_timed_out && !self.session.clipboard_remote_data_received() {
			self.warned_no_remote_clip = true;
			// 诊断细节只进日志：用户看 toast 只需要知道「没收到」以及怎么办。
			// 带诊断信息是给「又失效了」这类报障用的，日志里必须能直接看出
			// 是「服务端一条报文都没发」还是「发了但没数据」。
			let detail = match self.session.clipboard_last_server_message() {
				Some((kind, ago)) => {
					format!(
						"最近一条远端报文是「{kind}」，{:.1} 秒前",
						ago.as_secs_f32()
					)
				},
				None => "本会话没收到过任何远端报文".to_string(),
			};
			let broadcast = self.session.clipboard_server_broadcast();
			if broadcast {
				tracing::warn!("[剪贴板] 远端已广播内容但数据未到（协议层卡住，{detail}）");
			} else {
				tracing::warn!("[剪贴板] 远端没有把剪贴板变化发过来（{detail}）");
			}
			let hint = if broadcast {
				"剪贴板数据未到达，详见日志"
			} else {
				"没有收到远端复制的内容，请重新复制"
			};
			self.notify(hint.to_string(), true);
		}

		// 本地 → 远端：按间隔轮询（系统没有「剪贴板变更」的推送事件）
		if self.last_clip_poll.elapsed() >= CLIPBOARD_POLL_INTERVAL {
			self.last_clip_poll = std::time::Instant::now();

			// **文件优先**：Finder 复制文件时剪贴板上通常没有文本，
			// 文本轮询什么都读不到；反过来复制文本时文件列表为空，
			// 两条路径天然互斥，不用协调。
			//
			// ⚠️ 上面那句「通常没有文本」是错的：**Finder 复制文件时
			// 会把文件名/路径同时放进 `public.utf8-plain-text`**
			// （实测 arboard 在这份剪贴板上读得到 "probe-ok.png"）。
			// 两条分支都跑的话，文件格式列表刚上报就被紧跟着的文本
			// 格式列表覆盖——远端剪贴板变回纯文本，桌面 Ctrl+V 毫无反应
			// （这正是「Finder Cmd+C → 远端 Ctrl+V 无反应」的根因：
			// 无人值守钩子只写 `public.file-url`，读不到文本，所以测不出）。
			// 因此**剪贴板里只要有文件对象，就只报文件，文本分支一律跳过**。
			let files = crate::pasteboard_files::clipboard_files();
			let text_allowed = text_branch_allowed(&files);
			// 这一轮有没有真的把什么东西报给远端。用来判断后面要不要补
			// 那条「开嗓」的空文本——**不能只看 session 的标志位**：
			// 上报是交给会话线程发的，本帧它还没发出去，标志位仍是 false。
			let mut announced_now = false;
			// 这批路径里**真正能带过去**的（存在、读得到元数据）。
			//
			// 不能只看 `paths.is_empty()`：剪贴板上会挂着已经被删除/移走的
			// 文件 URL（复制完再删文件就会这样，**测试往系统剪贴板写临时文件
			// 又删掉也这样**）。那时 `paths` 非空却一个都传不过去，
			// 于是「没有东西可报」这条判断为假、开嗓被一个死链接挡住，
			// 整条链路从连上起就哑着——真机 16:59:29 那次就是这么挂的。
			let transferable = files
				.as_ref()
				.map(|f| collect_local_files(&f.paths))
				.unwrap_or_default();
			let has_transferable = !transferable.is_empty();
			match &files {
				Some(files) if !files.paths.is_empty() => {
					// 自己刚写进去的（远端文件落盘时挂的）——不能回推远端；
					// 同一个 changeCount 已经报过也不再重复。用序号而不是
					// 路径比对：用户对同一批文件再按一次 Cmd+C 会拿到新的
					// 序号，理应重新上报（上次可能远端没收到）。
					// 判「是不是刚从远端下载、由我们自己挂上剪贴板的」：
					// 序号相同 OR 路径集合相同都算自己人。Windows 的全局序号
					// 会被 rdpclip 的同步冲掉，必须靠路径兜底，否则刚下载的
					// 文件又被回推远端，乒乓到剪贴板错乱（真机 2026-11-23）。
					let same_paths = self.pushed_file_paths.as_ref().is_some_and(|pushed| {
						pushed.len() == files.paths.len()
							&& pushed.iter().all(|p| files.paths.contains(p))
					});
					if self.pushed_file_change_count != Some(files.change_count)
						&& !same_paths && self.last_files_change_count != Some(files.change_count)
					{
						if has_transferable {
							tracing::info!(
								"[剪贴板] 已把本地 {} 个文件挂上远端剪贴板，等远端粘贴",
								transferable.len()
							);
							self.last_files_change_count = Some(files.change_count);
							self.last_files_announced_at = Some(std::time::Instant::now());
							self.session.send_clipboard_files(transferable);
							announced_now = true;
						} else {
							// 死链接：说清楚是它挡住了，不然又是一轮「为什么没反应」
							tracing::info!(
								"[剪贴板] 剪贴板里的 {} 个文件路径一个都读不到（可能已被删除/移走），本轮当没有内容处理",
								files.paths.len()
							);
						}
					}
				},
				// 有文件对象但一个都带不过去（复制的是文件夹）：明确说一声。
				// 静默失败最难查——用户只会以为 Cmd+C 坏了。
				Some(files) if files.skipped > 0 => {
					if self.last_files_change_count != Some(files.change_count) {
						self.last_files_change_count = Some(files.change_count);
						tracing::warn!(
							"[剪贴板] 本地复制了 {} 项，全部是文件夹（暂不支持）",
							files.skipped
						);
						self.notify("文件夹暂不支持跨机粘贴，请复制文件".to_string(), true);
					}
				},
				Some(_) => {},
				// 读不到在 macOS 上是常态（剪贴板没有文件对象），压到 DEBUG
				None => tracing::debug!("[剪贴板] 本地剪贴板没有文件对象"),
			}

			// 剪贴板里是文件时不碰文本分支：两条格式列表会互相覆盖
			if text_allowed {
				match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
					Ok(text) => {
						if !text.is_empty() && text != self.last_synced {
							self.last_synced = text.clone();
							self.session.send_clipboard(text);
							announced_now = true;
							tracing::info!(
								"[剪贴板] 已把本地内容（{} 字）推给远端",
								self.last_synced.chars().count()
							);
						}
					},
					// 读不到剪贴板在 macOS 上是**常态**——剪贴板为空时 arboard
					// 就返回这个错，而我们每 500ms 轮询一次。INFO 会把日志刷满
					// （实测每分钟一百多条），压到 DEBUG。
					Err(error) => tracing::debug!("[剪贴板] 读本地剪贴板失败：{error}"),
				}
			}

			// ---- 开嗓 ----
			//
			// 本机没有可传内容（空剪贴板 / 只有图片 / 文件已被删）时也要报一条
			// 空文本：Windows 的 rdpclip 在客户端上报第一条格式列表之前不监听
			// 会话剪贴板，远端复制因此永远收不到（详见 `Clipboard::arm`、`should_arm`）。
			if should_arm(has_transferable, announced_now) && !self.session.clipboard_announced() {
				self.session.arm_clipboard();
			}
		}
	}

	/// 把本地剪贴板内容推给远端，并注入 Ctrl+V（`shift=true` 时注入
	/// Ctrl+Shift+V——用于「粘贴为纯文本」/ 终端粘贴）。
	///
	/// **文件优先，且不能退化成文本。**
	///
	/// Finder 复制文件时剪贴板上**同时**有 `public.file-url` 和
	/// `public.utf8-plain-text`（文本是文件名）。如果在 Daisy 窗口里按
	/// Cmd+V 时只把那段文本报给远端，服务端会把刚才的文件格式列表
	/// 覆盖成文本——用户切到远端粘贴，桌面上什么都不会出现。
	///
	/// 真机日志（2026-11-13）：
	/// ```text
	/// [输入] 兜底取到剪贴板 6 字
	/// [剪贴板] 上报格式列表 3 种：0xd / 0x10 / 0x1   ← 文件列表被覆盖
	/// ```
	fn paste_clipboard_to_remote(&mut self, shift: bool) {
		if let Some(files) = crate::pasteboard_files::clipboard_files()
			&& !files.paths.is_empty()
		{
			let local_files = collect_local_files(&files.paths);
			if !local_files.is_empty() {
				// **刚上报过就别再报一遍**：真机对照实测，粘贴时重复
				// 上报同一批文件，rdpclip 会变成「反复索要描述表、
				// 一次不问大小」，文件永远不落盘；只注入 Ctrl+V 则正常。
				let already_announced = self.last_files_change_count == Some(files.change_count)
					&& self
						.last_files_announced_at
						.is_some_and(|at| at.elapsed() < PASTE_REANNOUNCE_WINDOW);
				tracing::info!(
					"[剪贴板] 粘贴：本地剪贴板是 {} 个文件（{}）",
					local_files.len(),
					if already_announced {
						"刚上报过，直接注入 Ctrl+V"
					} else {
						"需要上报文件格式列表"
					}
				);
				// 记住这轮的序号：紧接着的轮询不该再上报一遍。
				self.pushed_file_change_count = Some(files.change_count);
				self.session
					.paste_files(local_files, !already_announced, shift);
				return;
			}
		}
		match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
			Ok(text) if !text.is_empty() => {
				self.last_synced = text.clone();
				self.session.paste(text, shift);
			},
			Ok(_) => tracing::info!("[剪贴板] 粘贴：剪贴板里既没有文件也没有文本"),
			Err(error) => tracing::warn!("[剪贴板] 粘贴：读本地剪贴板失败：{error}"),
		}
	}

	/// 补发 Ctrl+C / Ctrl+X 到远端（S8-63）。
	fn send_copy_to_remote(&mut self, cut: bool) {
		let (key, label) = if cut {
			(RdpKey::X, "Ctrl+X")
		} else {
			(RdpKey::C, "Ctrl+C")
		};
		self.inject_clipboard_combo(key, label);
	}

	/// 补发一个「Ctrl + 主键」的剪贴板组合到远端。
	///
	/// 主键不限于 C/X：Windows 的 `Ctrl+Insert` 同样是复制，egui-winit 也把
	/// 它吞成 `Event::Copy`。若一律按 Ctrl+C 补发，远端终端里就变成中断了。
	fn inject_clipboard_combo(&mut self, key: RdpKey, label: &str) {
		// Ctrl 必须**按住到底**，且按键之间不能连发——
		// `send_input` 是同步写通道的，四条连着发会被远端当成同一批，
		// Ctrl 被丢掉、远端只看到字母本身（粘贴路径已修，这里同理）。
		let event = |key: RdpKey, down: bool| InputEvent::Key {
			key,
			down,
			repeat: false,
		};
		self.session.send_input(event(RdpKey::ControlLeft, true));
		self.session.send_input(event(key, true));
		self.session.send_input(event(key, false));
		self.session.send_input(event(RdpKey::ControlLeft, false));
		tracing::debug!("剪贴板：已补发 {label} 到远端");
	}

	/// 把某个键作为「一次点按」补发给远端（按下 + 抬起）。
	///
	/// 修饰键沿用远端物理按着的状态：用于被 egui-winit 吞成剪贴板事件的
	/// `Ctrl/⌘+Shift+C/X` 这类组合——物理 Ctrl/Shift 已由普通转发按住，
	/// 这里只需补主键。
	fn forward_key_tap(&mut self, key: RdpKey) {
		self.session.send_input(InputEvent::Key {
			key,
			down: true,
			repeat: false,
		});
		self.session.send_input(InputEvent::Key {
			key,
			down: false,
			repeat: false,
		});
	}

	/// 记一条要显示给用户的提示（S8-63）。
	///
	/// 剪贴板**静默失败最难查**：按了 Cmd+C 什么都没发生，
	/// 用户只会以为键盘坏了。所以成功与失败都要说一声。
	fn notify(&mut self, text: String, is_error: bool) {
		self.pending = Some(RdpAction::Notice { text, is_error });
	}

	/// 远端文件的横幅：待确认（大文件）或下载中（进度）。
	///
	/// **为什么要有这个**：macOS 的 Finder 粘贴要求文件已经落在磁盘上
	/// （File Promise 只对拖放生效，见 `deferred_clipboard_mac` 顶部），
	/// 所以「复制即下载」是 mac 唯一能粘贴的路子。可两级 RDP 链里
	/// （mac → win-dev → 管理机）用户在管理机复制的文件常常只想
	/// 粘在中间那台，最外层自动下载就是白传几个 GB——实测 0.6 MB/s，
	/// 2 GB 要一小时。所以超过阈值先问一句，小文件仍然无感直下。
	///
	/// 下载中也要显示：几 GB 的传输没有进度，用户只能猜是不是卡死了。
	fn clipboard_banner(&mut self, ui: &mut egui::Ui) {
		// **必须浮在画面上，不能占布局高度**：分辨率「跟随窗口」是按可用
		// 区域算的，横幅出现/消失会让远端分辨率来回抖两次。
		//
		// 锚点取**画面区域左下角**，不能用 `max_rect()`：那是整个标签页的
		// 矩形（含工具栏），横幅会正好盖住工具栏。
		// 这里已经画完单行工具栏，`available_rect_before_wrap()` 就是画面区域。
		// 放左下而不是左上：上面是远端窗口的标题栏/菜单，左下压在任务栏上，
		// 遮住的都是静态界面；也避开右下角的 toast。
		// 独立窗口（画面不在这儿）时退回到标签页矩形，别让 constrain 把浮层挤没。
		let mut area = ui.available_rect_before_wrap();
		if area.width() < 80.0 || area.height() < 40.0 {
			area = ui.max_rect();
		}
		let anchor = area.left_bottom() + egui::vec2(12.0, -12.0);
		let tokens = design::tokens(ui.ctx());

		if let Some((files, total)) = self.session.pending_clipboard_download() {
			let megabyte = total as f64 / 1_048_576.0;
			let headline = match files.as_slice() {
				[(name, _)] => format!("远端复制了「{name}」（{megabyte:.1} MB）"),
				_ => format!("远端复制了 {} 个文件（{megabyte:.1} MB）", files.len()),
			};
			egui::Area::new(egui::Id::new("rdp-clipboard-banner"))
				.fixed_pos(anchor)
				.pivot(egui::Align2::LEFT_BOTTOM)
				.order(egui::Order::Foreground)
				.constrain_to(area)
				.show(ui.ctx(), |ui| {
					banner_frame(&tokens).show(ui, |ui| {
						ui.horizontal(|ui| {
							ui.label(headline);
							ui.weak("要传到这台 Mac 吗？");
							if design::filled_button(ui, "接收").clicked() {
								self.session.accept_pending_clipboard_download();
							}
							if design::ghost_button(ui, "忽略").clicked() {
								self.session.discard_pending_clipboard_download();
							}
						});
					});
				});
			return;
		}

		if let Some((done, total)) = self.session.clipboard_download_progress() {
			// 下载进度不会带来画面帧：会话线程只在收到远端画面时才叫醒界面。
			// 不主动续帧的话，百分比会停在打开那一刻，用户以为卡死。
			ui.ctx().request_repaint_after(Duration::from_millis(200));
			let fraction = if total > 0 {
				(done as f32 / total as f32).clamp(0.0, 1.0)
			} else {
				0.0
			};
			// 进度浮层没有可点的控件：关掉交互，让点击穿透到远端桌面
			// （它压在任务栏上时，不能让人点不动开始按钮）。
			egui::Area::new(egui::Id::new("rdp-clipboard-banner"))
				.fixed_pos(anchor)
				.pivot(egui::Align2::LEFT_BOTTOM)
				.order(egui::Order::Foreground)
				.constrain_to(area)
				.interactable(false)
				.show(ui.ctx(), |ui| {
					banner_frame(&tokens).show(ui, |ui| {
						ui.horizontal(|ui| {
							ui.label("正在接收远端文件");
							ui.add(
								egui::ProgressBar::new(fraction)
									.desired_width(120.0)
									.show_percentage(),
							);
							ui.weak(format!(
								"{:.1} / {:.1} MB",
								done as f64 / 1_048_576.0,
								total as f64 / 1_048_576.0
							));
						});
					});
				});
		}
	}
	/// 接收服务端的光标状态：`Some(sprite)` 存下原始位图，`None` 隐藏光标。
	///
	/// 缩放要等绘制时量出「远端像素 → 逻辑点」的比例才能做，所以这里只保存
	/// 原始位图，由 [`Self::refresh_cursor_image`] 在 `draw_cursor` 里按当前
	/// 画面比例生成并缓存系统光标。
	fn upload_cursor(&mut self, seq: u64, cursor: Option<&daisy_rdp::CursorSprite>) {
		if seq == self.cursor_seq {
			return;
		}
		self.cursor_seq = seq;
		self.cursor_image_key = None;
		let Some(cursor) = cursor else {
			// 服务端让光标消失（全屏视频、触摸模式等）：丢掉旧位图，
			// 别把上一张过期形状继续显示
			self.cursor_hidden = true;
			self.cursor_sprite = None;
			self.cursor_image = None;
			tracing::debug!("服务端要求隐藏光标");
			return;
		};
		self.cursor_hidden = false;
		self.cursor_sprite = Some(cursor.clone());
		tracing::debug!(
			"已接收服务端光标：{}x{} 热点({}, {})",
			cursor.width,
			cursor.height,
			cursor.hot_x,
			cursor.hot_y
		);
	}

	/// 按当前画面显示比例更新 [`Self::cursor_image`]。
	///
	/// 光标序号与缩放都不变时直接复用缓存，避免每帧重采样与重复上传系统光标。
	fn refresh_cursor_image(&mut self, image_rect: egui::Rect, pixels_per_point: f32) {
		let Some(sprite) = self.cursor_sprite.as_ref() else {
			return;
		};
		let scale = cursor_display_scale(image_rect, self.frame_size, pixels_per_point);
		let key = (
			self.cursor_seq,
			[
				(scale[0] * 1000.0).round() as u32,
				(scale[1] * 1000.0).round() as u32,
			],
		);
		if self.cursor_image_key == Some(key) {
			return;
		}
		let image = scaled_cursor_image(sprite, scale);
		tracing::debug!(
			"已更新系统光标：{}x{} → {}x{} 热点({}, {})",
			sprite.width,
			sprite.height,
			image.size[0],
			image.size[1],
			image.hotspot[0],
			image.hotspot[1]
		);
		self.cursor_image = Some(image);
		self.cursor_image_key = Some(key);
	}

	/// 无人值守验证：按 [`SMOKE_CLIP_FILES_ENV`] 把文件挂上系统剪贴板。
	///
	/// 必须等首帧（连接稳定）之后触发；写入走 [`crate::pasteboard_files::put_files`]
	/// 与 Finder 相同的路径，轮询会自动读到并上报远端。
	fn smoke_clip_files(&mut self) {
		let Some((paths, at)) = &mut self.smoke_clip_files else {
			return;
		};
		if self.first_frame_at.is_none() {
			return;
		}
		let Some(deadline) = *at else {
			return;
		};
		if std::time::Instant::now() < deadline {
			return;
		}
		*at = None;
		tracing::info!(
			"[冒烟] 把 {} 个文件挂上系统剪贴板：{:?}",
			paths.len(),
			paths
		);
		match crate::pasteboard_files::put_files(paths) {
			Some(change_count) => {
				// 轮询读到这批文件时不能跳过：清掉「自己写的」标记，
				// 让它真的上报远端（这正是本次要验的链路）
				self.pushed_file_change_count = None;
				tracing::info!("[冒烟] 已写入剪贴板 changeCount={change_count}");
			},
			None => tracing::warn!("[冒烟] 写剪贴板失败"),
		}
	}

	/// 无人值守验证：模拟「用户在 Daisy 窗口里按 Cmd+V」（见 [`SMOKE_PASTE_ENV`]）。
	fn smoke_paste(&mut self) {
		let Some(deadline) = self.smoke_paste_at else {
			return;
		};
		if self.first_frame_at.is_none() || std::time::Instant::now() < deadline {
			return;
		}
		self.smoke_paste_at = None;
		tracing::info!("[冒烟] 模拟用户在 Daisy 窗口按 Cmd+V");
		self.paste_clipboard_to_remote(false);
	}

	/// 无人值守验证：按 [`SMOKE_RESOLUTION_ENV`] 自动改一次分辨率。
	///
	/// 走的是与用户点下拉**完全相同**的路径（`want` → 防抖 → `resize`），
	/// 所以它验的是整条链路，不是某个内部函数。
	fn smoke_resolution(&mut self, ctx: &egui::Context) {
		if self.smoke_resolution_sent {
			return;
		}
		// 通道没就绪就入队也没用——等 `DisplayReady` 之后再说
		if !self.resolution.ready {
			return;
		}
		let Ok(spec) = std::env::var(SMOKE_RESOLUTION_ENV) else {
			return;
		};
		// 给首帧和通道握手留出时间，与输入钩子用同一个延迟
		if self
			.first_frame_at
			.is_none_or(|at| at.elapsed() < SMOKE_INPUT_DELAY)
		{
			return;
		}
		self.smoke_resolution_sent = true;

		if spec.trim() == "follow" {
			tracing::info!("无人值守分辨率钩子：切到跟随窗口");
			self.resolution.follow = true;
			self.resolution.compat = false;
			self.resolution.preset = None;
			return;
		}
		let Some((width, height)) = spec.trim().split_once('x') else {
			tracing::warn!("{SMOKE_RESOLUTION_ENV} 的取值「{spec}」不是 WxH，已忽略");
			return;
		};
		let (Ok(width), Ok(height)) = (width.trim().parse(), height.trim().parse()) else {
			tracing::warn!("{SMOKE_RESOLUTION_ENV} 的取值「{spec}」不是数字，已忽略");
			return;
		};
		tracing::info!("无人值守分辨率钩子：请求 {width}×{height}");
		self.resolution.follow = false;
		self.resolution.compat = false;
		self.resolution.preset = RESOLUTION_PRESETS
			.iter()
			.map(|(size, _, _)| *size)
			.find(|size| *size == (width, height));
		if self.resolution.preset.is_none() {
			self.resolution.custom = (width, height);
		}
		self.resolution.want((width, height));
		// 桌面静止时 egui 在空闲、没人驱动 `flush_resolution`——
		// 不主动叫醒一次，钩子的请求会永远停在 pending（真机实测）。
		ctx.request_repaint_after(RESIZE_DEBOUNCE + Duration::from_millis(100));
	}

	/// 无人值守验证：按 [`SMOKE_INPUT_ENV`] 逐步注入输入脚本。
	///
	/// 一步一发、步间留 [`SMOKE_STEP_GAP`]：远端把上一步的结果画出来
	/// （弹出对话框、移动焦点）需要时间，一次性灌进去会打到空处。
	fn smoke_input(&mut self, ctx: &egui::Context) {
		// 只解析一次；环境变量没设就彻底不参与
		if self.smoke_steps.is_none() {
			let Ok(spec) = std::env::var(SMOKE_INPUT_ENV) else {
				return;
			};
			match parse_script(&spec) {
				Ok(steps) => {
					tracing::info!("无人值守输入脚本：{} 步（{spec}）", steps.len());
					self.smoke_steps = Some(steps);
				},
				// 解析失败也记成空脚本：否则每帧都重新解析、日志刷屏
				Err(error) => {
					tracing::warn!("{SMOKE_INPUT_ENV} 解析失败：{error}（取值「{spec}」）");
					self.smoke_steps = Some(Vec::new());
				},
			}
		}
		let Some(steps) = self.smoke_steps.as_ref() else {
			return;
		};
		if self.smoke_cursor >= steps.len() {
			return;
		}
		// 等首帧满 [`SMOKE_INPUT_DELAY`] 再发——见该常量的说明
		let Some(first_frame) = self.first_frame_at else {
			return;
		};
		if first_frame.elapsed() < SMOKE_INPUT_DELAY {
			return;
		}

		// 到点才发下一步。桌面静止时没有输入事件，egui 不会自己再来一帧，
		// 所以必须显式申请重绘，否则脚本会卡在中间不再推进。
		let now = std::time::Instant::now();
		if let Some(at) = self.smoke_next_at
			&& now < at
		{
			ctx.request_repaint_after(at - now);
			return;
		}

		let step = steps[self.smoke_cursor].clone();
		self.smoke_cursor += 1;
		let mut gap = SMOKE_STEP_GAP;
		match step {
			Step::Wait(duration) => gap = duration,
			// 指针位置只能靠 PointerMove 更新，而脚本化移动本机鼠标做不到
			Step::Move(x, y) => {
				tracing::info!("无人值守输入脚本：把指针移到 ({x}, {y})");
				self.last_pointer = Some((x, y));
				self.session.send_input(InputEvent::PointerMove { x, y });
			},
			Step::Click(x, y) => {
				tracing::info!("无人值守输入脚本：在 ({x}, {y}) 点一下左键");
				self.last_pointer = Some((x, y));
				self.session.send_input(InputEvent::PointerMove { x, y });
				for down in [true, false] {
					self.session.send_input(InputEvent::PointerButton {
						button: RdpPointerButton::Left,
						down,
						x,
						y,
					});
				}
			},
			Step::Drag(x1, y1, x2, y2, steps_count) => {
				tracing::info!(
					"无人值守输入脚本：从 ({x1}, {y1}) 拖到 ({x2}, {y2})，共 {steps_count} 段"
				);
				self.session
					.send_input(InputEvent::PointerMove { x: x1, y: y1 });
				self.session.send_input(InputEvent::PointerButton {
					button: RdpPointerButton::Left,
					down: true,
					x: x1,
					y: y1,
				});
				// 每段之间让出一点时间：拖动要像人手，服务端才会按「连续更新」
				// 处理（一次性灌完等于瞬移，服务端只发一次窗口重绘）
				for i in 1..=steps_count {
					let t = f32::from(i) / f32::from(steps_count);
					let x = f32::from(x1) + (f32::from(x2) - f32::from(x1)) * t;
					let y = f32::from(y1) + (f32::from(y2) - f32::from(y1)) * t;
					let (x, y) = (x.round() as u16, y.round() as u16);
					self.session.send_input(InputEvent::PointerMove { x, y });
					std::thread::sleep(Duration::from_millis(12));
				}
				self.session.send_input(InputEvent::PointerButton {
					button: RdpPointerButton::Left,
					down: false,
					x: x2,
					y: y2,
				});
				self.last_pointer = Some((x2, y2));
			},
			Step::Wheel(x, y, notches) => {
				tracing::info!("无人值守输入脚本：在 ({x}, {y}) 滚 {notches} 格");
				self.last_pointer = Some((x, y));
				self.session.send_input(InputEvent::PointerMove { x, y });
				// 一次发一格：远端按 `WHEEL_DELTA` 的倍数累加，整段一次发也行，
				// 但逐格更接近真实滚轮，且每格都能被服务端单独处理
				let step = if notches.is_negative() { -1 } else { 1 };
				for _ in 0..notches.abs() {
					self.session.send_input(InputEvent::Wheel {
						axis: WheelAxis::Vertical,
						delta: step * WHEEL_DELTA,
						x,
						y,
					});
				}
			},
			Step::Type(text) => {
				let events = type_events(&text);
				tracing::info!(
					"无人值守输入脚本：敲入「{text}」（{} 条事件）",
					events.len()
				);
				for event in events {
					self.session.send_input(event);
				}
			},
			Step::Chord(keys) => {
				let events = chord_events(&keys);
				tracing::info!("无人值守输入脚本：组合键 {keys:?}");
				for event in events {
					self.session.send_input(event);
				}
			},
		}
		self.smoke_next_at = Some(now + gap);
		ctx.request_repaint_after(gap);
	}

	/// 记下桌面尺寸；真的变了就作废与坐标相关的缓存。
	///
	/// 分辨率一变，旧坐标对应的已是另一块区域，直接沿用会点偏。
	/// **不动 `remote_buttons`**：那里面记的是"远端还按着哪个键"，
	/// 丢掉它就再也没机会补一条抬起了。
	fn set_frame_size(&mut self, size: [u32; 2]) {
		if self.frame_size != size {
			// 服务端主动改尺寸（应用 disp 请求、或回退）必须留痕——
			// 「分辨率自己跳回去」这类问题没有这条日志就只能靠截图猜。
			tracing::info!("[分辨率] 远端画面尺寸变为 {}×{}", size[0], size[1]);
		}
		if self.frame_size == size {
			return;
		}
		self.frame_size = size;
		self.last_pointer = None;
		self.wheel_accum = egui::Vec2::ZERO;
		// **工具栏要显示远端的真实尺寸，不是我们请求的尺寸。**
		//
		// 服务端会把请求夹进自己的能力范围（也可能整个忽略），
		// 那时界面若还写着「1280×800」而画面是 1024×768，
		// 用户只会觉得这个下拉在骗人。
		//
		// 只在**没发过任何请求**时同步一次：用户主动改过之后，
		// 尺寸变化本来就是他这次请求的结果，不该被再改回去。
		if self.resolution.last_sent == Some(self.resolution.connection_size) {
			// 远端给的是缩小后的尺寸，乘回倍数才是用户看到的目标值
			self.resolution.sync_to(unscaled_size(
				(size[0], size[1]),
				remote_zoom_percent(self.scale.mode, self.dpi),
			));
		}
	}

	/// 把一块画面更新（整屏或脏矩形）上传到纹理。
	///
	/// 整屏走 `set`（首次、换分辨率）；局部更新走 `set_partial`，只重传
	/// 脏矩形那一块——远端 200% DPI 后整屏 1800×1382 约 10 MB，每帧整张
	/// 上传会把界面拖慢。像素由 `daisy-rdp` 直接给出预乘 RGBA 的 `u32`，
	/// 这里零拷贝成 `egui::Color32`，不再经过 `from_rgba_unmultiplied`
	/// 那次逐像素（debug 构建里 2.5M 像素要 ~90ms）的转换。
	fn upload_update(&mut self, ctx: &egui::Context, update: FrameUpdate) {
		let seq = update.seq;
		// 同一帧不重复上传（会话层已过滤，这里是防御）
		if seq == self.uploaded_seq && self.texture.is_some() {
			return;
		}
		let FrameUpdate {
			width,
			height,
			rect,
			full,
			pixels,
			..
		} = update;
		let size_matches = self.texture.is_some() && self.frame_size == [width, height];
		if !full && !size_matches {
			// 局部更新必须贴在已有、同尺寸的纹理上；没对上就丢这一块，
			// 下一个整屏更新（换分辨率/首帧）会重建纹理
			tracing::warn!(
				"[画面] 收到 {}×{} 的局部更新 {:?}，但纹理状态不匹配，已忽略",
				width,
				height,
				rect
			);
			return;
		}
		self.set_frame_size([width, height]);
		let image = egui::ColorImage::new([rect.w as usize, rect.h as usize], color_pixels(pixels));
		match &mut self.texture {
			Some(handle) if !full => {
				handle.set_partial(
					[rect.x as usize, rect.y as usize],
					image,
					egui::TextureOptions::LINEAR,
				);
			},
			Some(handle) => handle.set(image, egui::TextureOptions::LINEAR),
			None => {
				self.texture =
					Some(ctx.load_texture("daisy-rdp-frame", image, egui::TextureOptions::LINEAR));
			},
		}
		self.uploaded_seq = seq;
	}

	/// 按缩放设置绘制画面；`interactive` 为真时还接管键鼠输入。
	///
	/// 会话已断开时传 `false`：那条会话已经没有输入的去处，把事件发过去
	/// 只会得到一串「线程已退出，输入被丢弃」的日志。
	///
	/// **远端光标也必须一起停画**：它是贴着 `last_pointer` 画的，断开之后
	/// 那个坐标再也不会更新——本机光标又被 `CursorIcon::None` 藏了，
	/// 用户看到的就是「鼠标僵在断开那一刻的位置，怎么动都不走」。
	fn paint_frame(&mut self, ui: &mut egui::Ui, interactive: bool) {
		// 「跟随窗口」要用下一帧的可用区域，无论纹理到没到都先量下来：
		// `DisplayReady` 常常早于首帧，之前只在有纹理时才量，会让首次
		// 跟随请求一直排不上队。
		self.avail = ui.available_size();
		let Some(texture) = self.texture.as_ref().map(|handle| handle.id()) else {
			if interactive {
				ui.vertical_centered(|ui| {
					ui.add_space(60.0);
					ui.spinner();
					ui.add_space(8.0);
					ui.label("已连接，等待首帧画面…");
				});
			}
			return;
		};

		let frame = egui::vec2(self.frame_size[0] as f32, self.frame_size[1] as f32);
		let avail = self.avail;
		if frame.x <= 0.0 || frame.y <= 0.0 || avail.x <= 0.0 || avail.y <= 0.0 {
			return;
		}

		let geometry = scale_geometry(
			self.scale.mode,
			self.scale.factor,
			self.dpi as f32 / 100.0,
			frame,
			avail,
			ui.ctx().pixels_per_point(),
		);
		// 尺寸下限 1 点：0 尺寸的控件拿不到交互事件
		let size = geometry.size.max(egui::vec2(1.0, 1.0));

		match geometry.overflow {
			// 画得比窗口大：给滚动条，否则只能看到左上角一块
			Overflow::Scroll => {
				// 只允许拖动滚动条平移画面：滚轮留给远端应用滚动，
				// 不能把本机视图一起滚走（否则滚轮会同时滚远端和平移画面）；
				// 拖拽画面本身也用于远端的鼠标拖拽，不拿来做滚动。
				//
				// 实心滚动条会占掉右侧/底部一条：画布交互必须排除这条滚动条
				// 区域，否则点滚动条会被当成点远端、还会把焦点抢回画布。
				design::apply_rdp_scroll_style(ui);
				egui::ScrollArea::both()
					.auto_shrink([false, false])
					.scroll_source(egui::containers::scroll_area::ScrollSource::SCROLL_BAR)
					.show(ui, |ui| {
						let (rect, response) =
							ui.allocate_exact_size(size, egui::Sense::click_and_drag());
						ui.painter()
							.image(texture, rect, full_uv(), egui::Color32::WHITE);
						if interactive {
							let visible = ui.clip_rect().intersect(rect);
							// 必须先更新本帧指针坐标再画光标，否则光标永远慢一帧
							self.track_pointer(ui, &response, rect, Some(visible));
							self.draw_cursor(ui, rect, Some(visible));
							self.input(ui, &response, rect, Some(visible));
						}
					});
			},
			// 适应窗口 / 铺满：占满可用区，把画面摆在中间。
			// 铺满时画面比 avail 还大，四周一圈由面板自己裁掉。
			Overflow::Fits | Overflow::Crop => {
				let (rect, response) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());
				let image_rect = egui::Rect::from_center_size(rect.center(), size);
				ui.painter()
					.image(texture, image_rect, full_uv(), egui::Color32::WHITE);
				if interactive {
					// 同上：本帧最新指针先写进 last_pointer，再画
					self.track_pointer(ui, &response, image_rect, None);
					self.draw_cursor(ui, image_rect, None);
					self.input(ui, &response, image_rect, None);
				}
			},
		}
	}

	/// 把 Windows 光标注册成**系统光标**（硬件光标层），而不是画进画面帧。
	///
	/// ## 为什么不能再画进画面
	/// 旧实现把光标位图贴进 egui 帧并 `set_cursor_icon(None)` 藏掉系统箭头。
	/// 单级尚可，两级嵌套（本机 → A → B）时延极大：A 上的 B 光标必须等
	/// A 重绘 → A 桌面截屏/编码 → A→本机回传 → 本机重绘才动一下，相当于
	/// 把光标绑在整条 RDP 画面管线上（2×RTT + 两级帧率 + 两级帧合并）。
	/// mstsc 不慢正是因为光标走 OS/DWM 硬件层，位置由本机指针直接决定，
	/// 跟远端画面回传无关。
	///
	/// 现在通过 [`egui::Context::set_cursor_image`] 安装自定义光标：OS 直接
	/// 按当前指针位置绘制，不等本帧重绘也不等画面回传；嵌套时 A 的 RDP
	/// 服务端还会通过独立的 pointer 消息把形状/位置转发给本机，同样零画面延迟。
	/// 位图尺寸与热点按 [`cursor_display_scale`] 从远端像素折算，避免自动 DPI
	/// （远端 200%）下系统光标尺寸不对（Windows 上还要按物理像素换算）。
	///
	/// `set_cursor_image` 在 `PlatformOutput` 里是 sticky 的，所以每帧开头
	/// 必须先清空，只有满足全部条件时才重新设上；否则移出画布后远端光标
	/// 会一直贴在工具栏/侧边栏上。
	fn draw_cursor(&mut self, ui: &mut egui::Ui, image_rect: egui::Rect, clip: Option<egui::Rect>) {
		ui.ctx().set_cursor_image(None);
		// **窗口不是活动窗口时不接管光标**。
		// 这时 macOS 会强制显示本机的箭头光标（隐藏会被系统重置），
		// 而我们若照旧套上远端光标，用户就同时看到两个指针。
		if !ui.ctx().input(|input| input.focused) {
			return;
		}
		// 指针不在画面上（甚至不在窗口上）：交还本机光标
		if !pointer_over_desktop(image_rect, ui.ctx().pointer_latest_pos()) {
			return;
		}
		// 滚动条区域不是画布：光标停在滚动条上时交还本机光标
		if let (Some(clip), Some(pos)) = (clip, ui.ctx().pointer_latest_pos())
			&& !clip.contains(pos)
		{
			return;
		}
		// 指针被浮在画面上方的层接住了（分辨率/缩放下拉、右键菜单、tooltip）：
		// 此时交还本机光标。注意 `layer_id_at` 只查登记过的 Area 层，指针在
		// 画布上时返回 `None`（Background 不在册），不能当成「有东西挡着」。
		if let Some(pos) = ui.ctx().pointer_latest_pos()
			&& matches!(ui.ctx().layer_id_at(pos), Some(top) if top != ui.layer_id())
		{
			return;
		}
		// 服务端主动隐藏了光标：不显示任何位图，但本机光标也必须保持隐藏
		if self.cursor_hidden {
			ui.ctx().set_cursor_icon(egui::CursorIcon::None);
			self.hide_local_cursor = true;
			return;
		}
		self.refresh_cursor_image(image_rect, ui.ctx().pixels_per_point());
		let Some(image) = self.cursor_image.clone() else {
			return;
		};
		ui.ctx().set_cursor_image(Some(image));
		// 不支持位图光标的后端会回退到这里；正常后端位图优先
		ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
		self.hide_local_cursor = true;
	}

	/// 追踪本帧指针位置：逐条转发 `PointerMove` 并更新 [`Self::last_pointer`]。
	///
	/// 把本帧最终坐标先记进 `last_pointer`（`pointer_button` 要拿它算按键
	/// 坐标），再去处理 `input()`；远端光标本身走系统光标层、不依赖这里。
	///
	/// **逐条消费本帧的 `Event::PointerMoved`**，而不只取 `pointer_latest_pos()`：
	/// egui 一帧里可能攒了多条系统原始鼠标移动事件，旧的「一帧只发最后一个
	/// 坐标」会把中间轨迹全合并掉；两级嵌套（本机 → A → B）时每一级都合并
	/// 一次，光标延迟被帧率放大。按原始事件逐条转发，与 mstsc 的注入频率对齐。
	fn track_pointer(
		&mut self,
		ui: &egui::Ui,
		response: &egui::Response,
		image_rect: egui::Rect,
		clip: Option<egui::Rect>,
	) {
		// 组合键管理对话框打开时不转发远端输入：在表单里输入组合键名
		// 不能同时被当成按键送给远端（指针可能还停在画面上）。
		if self.shortcuts_open {
			return;
		}
		// 二级对话框打开时，指针滑过画布不该带着远端光标一起动
		if crate::views::any_dialog_open(ui.ctx()) {
			return;
		}
		// 不需要焦点：鼠标划过就该动
		if !(response.hovered() || response.is_pointer_button_down_on()) {
			return;
		}
		let events = ui.ctx().input(|input| input.events.clone());
		let mut coords = pointer_move_coords(
			&events,
			image_rect,
			self.frame_size,
			clip,
			self.last_pointer,
		);
		// 没有新坐标时按 egui 记录的当前指针兜底一次：弹层刚关闭、首次进入
		// 画面这类情形下指针可能已变，而移动事件落在前几帧。
		if coords.is_empty()
			&& let Some(pos) = ui.ctx().pointer_latest_pos()
			&& image_rect.contains(pos)
			&& clip.is_none_or(|clip| clip.contains(pos))
			&& let Some(coord) = desktop_pos(image_rect, self.frame_size, pos)
			&& self.last_pointer != Some(coord)
		{
			coords.push(coord);
		}
		for coord in coords {
			// 最后一个坐标就是本帧指针位置，紧接着的 `draw_cursor` 用它绘制
			self.last_pointer = Some(coord);
			self.session.send_input(InputEvent::PointerMove {
				x: coord.0,
				y: coord.1,
			});
		}
	}

	/// 把 egui 的键鼠事件翻译成 [`InputEvent`] 发给会话线程。
	fn input(
		&mut self,
		ui: &egui::Ui,
		response: &egui::Response,
		image_rect: egui::Rect,
		clip: Option<egui::Rect>,
	) {
		// 组合键管理对话框打开时不转发远端输入（原因同 `track_pointer`）。
		if self.shortcuts_open {
			return;
		}
		// 指针在滚动条区域时不算在画布上：既不能抢焦点，也不能把事件发给远端
		let pointer_in_canvas = clip.is_none_or(|clip| {
			ui.ctx()
				.pointer_latest_pos()
				.is_some_and(|pos| clip.contains(pos))
		});
		// 点一下就把键盘焦点拿过来，之后按键才归远端
		if pointer_in_canvas && (response.clicked() || response.drag_started()) {
			response.request_focus();
		}

		// 键盘焦点在别的控件上（例如二级对话框里的输入框、侧边栏搜索框）：
		// 这一帧的输入——尤其是 Event::Paste / Copy / Cut——都属于那个控件，
		// 不能因为画布没在键盘焦点上就顺手把剪贴板发去远端。
		// 注意上面刚把「点画布」的焦点拿回来，所以点画布时不算被拦。
		let foreign_focus = focus_is_elsewhere(ui.ctx(), response.id);
		if foreign_focus {
			tracing::debug!("[输入] 键盘焦点在本地控件上：跳过远端输入转发");
			return;
		}
		// 二级对话框打开但焦点暂时不在具体控件上：指针/滚轮仍可操作远端，
		// 键盘与剪贴板快捷键必须留给对话框（新建主机里 Ctrl/Cmd+V 是填表单）。
		let dialog_open = crate::views::any_dialog_open(ui.ctx());
		if dialog_open {
			tracing::debug!("[输入] 二级对话框打开：跳过远端键盘/剪贴板转发");
		}

		// **剪贴板快捷键不受焦点门控约束。**
		//
		// `Event::Paste` / `Copy` / `Cut` 是 **egui-winit 在窗口层面**
		// 产出的（`on_keyboard_input` 里直接 `return`，连 `Event::Key`
		// 都不发），它们表达的是「用户按了 Cmd+V」这个**应用级**动作，
		// 与远端画布有没有焦点无关。
		//
		// 而下面的焦点门控是给 `Event::Key` / `PointerButton` 用的——
		// 那些确实要求焦点，否则焦点在主机列表上敲 A 会把字母发给远端。
		//
		// 之前剪贴板和按键一起被挡在门控后面，结果是：
		// **只要没点过画面，Cmd+V 就完全没反应**，现象只是「粘贴没反应」，
		// 毫无线索指向焦点。现在分两趟：先处理剪贴板，再看焦点。
		// ---- 按键级兜底：直接认 Cmd/Ctrl+V，不依赖 `Event::Paste` ----
		//
		// 为什么需要兜底：`Event::Paste` 由 egui-winit 产出，
		// 而它要先 `self.clipboard.get()` 拿到内容才会 push 事件。
		// 万一剪贴板后端没就绪（arboard 初始化失败会退回到应用内的
		// 假剪贴板、`get()` 返回 None），`Event::Paste` 就**永远不产出**——
		// 而现象只是「Cmd+V 没反应」，毫无线索。
		//
		// 这里直接读原始按键：`V` 按下且带 command/ctrl 修饰键，
		// 就自己从系统剪贴板取文本、主动触发粘贴。
		// 这样即便 `Event::Paste` 这条路整个失效，Cmd+V 依然能用。
		if !dialog_open {
			let events = ui.ctx().input(|input| input.events.clone());
			// **同帧去重**：Cmd+V 由 egui-winit 直接产出 `Event::Paste`，
			// 而 Ctrl+V 不产出 Paste、只产出 `Event::Key{V}`（mac 上
			// `is_paste_command` 只看 `modifiers.command`）。
			//
			// 两条路各自都能完成粘贴，但**一次按键只能粘一次**：
			// 某帧已经拿到 Paste 就不再兜底。两种修饰键都会按的用户
			// （Windows 习惯 Ctrl、mac 习惯 Cmd）不会因此粘出两份。
			let paste_from_event = events
				.iter()
				.any(|event| matches!(event, egui::Event::Paste(_)));
			for event in events {
				let egui::Event::Key {
					key,
					physical_key,
					pressed: true,
					modifiers,
					..
				} = event
				else {
					continue;
				};
				// 用**事件自带的** modifiers，而不是本帧的 input.modifiers：
				// 用户松手很快时，那一帧的全局修饰键状态可能已经归零，
				// 判据就失效了。
				if !is_paste_shortcut(modifiers, key, physical_key) {
					continue;
				}
				if paste_from_event {
					tracing::info!("[输入] 本帧已有 Event::Paste，跳过兜底（避免粘两次）");
					continue;
				}
				tracing::info!("[输入] 兜底捕获 Cmd/Ctrl+V");
				// 同样走「文件优先」：这里原来只读文本，
				// 直接把远端的文件格式列表覆盖成文本了。
				// 带 Shift 时（Ctrl+Shift+V）保留 Shift，注入 Ctrl+Shift+V。
				self.paste_clipboard_to_remote(is_shift_clipboard_shortcut(modifiers));
			}
		}

		let mut live_modifiers = ui.ctx().input(|input| input.modifiers);
		for event in ui.ctx().input(|input| input.events.clone()) {
			// 剪贴板事件（Copy/Cut/Paste）不携带修饰键快照，只能看它**之前**
			// 最后一个 ModifiersChanged；不能直接读帧末的 `input.modifiers`——
			// 用户快速松手时，同一批事件里可能先按下后松开，帧末已经归零。
			if let egui::Event::ModifiersChanged(modifiers) = &event {
				live_modifiers = *modifiers;
				continue;
			}
			// **任何键盘事件都记一条**——判定「按键有没有到 egui」。
			// 前面十三轮我一直在查下游，却从没确认过最上游这一步。
			//
			// 但这是**每键两条**的量级，打字时会把真正有用的行淹掉，
			// 所以压到 DEBUG：排查时 `DAISY_LOG=debug` 就能全部拿回来。
			if let egui::Event::Key { key, pressed, .. } = &event {
				tracing::debug!("[输入] 收到按键 {key:?} pressed={pressed}");
			}
			match event {
				egui::Event::ModifiersChanged(_) => {},
				egui::Event::Paste(text) if !dialog_open => {
					// 带 Shift 的粘贴（Ctrl+Shift+V）保留 Shift：交给下方按原组合
					// 处理（仍会先同步剪贴板内容，只是注入 Ctrl+Shift+V）。
					if is_shift_clipboard_shortcut(live_modifiers) {
						tracing::debug!("[输入] 收到 Shift 组合的 Paste：保留 Shift 交给下方");
						continue;
					}
					tracing::info!("[输入] 收到 Event::Paste（{} 字）", text.chars().count());
					// **不直接用事件里的文本**：剪贴板里是文件时 winit 只给
					// 文件名那一小段文本，照它上报会把远端的文件格式列表
					// 覆盖掉。统一走「文件优先」的判定。
					self.paste_clipboard_to_remote(false);
				},
				egui::Event::Copy if !dialog_open => {
					// Ctrl/⌘+Shift+C：egui-winit 只看主修饰键，也把它吞成了
					// Copy；照常规注入 Ctrl+C 会丢掉 Shift（终端/IDE 里
					// Ctrl+Shift+C 是复制，Ctrl+C 却是中断）。保留 Shift 按原组合转发。
					if is_shift_clipboard_shortcut(live_modifiers) {
						tracing::debug!("[输入] 收到 Shift 组合的 Copy：保留 Shift 交给下方");
						continue;
					}
					// Windows 上 Ctrl+Insert 也产出 Event::Copy；与 Ctrl+C 同为
					// 复制，但补发 Ctrl+C 到远端终端会变成中断，按系统按键状态
					// 区分后原样补发 Ctrl+Insert。
					let insert_copy =
						cfg!(target_os = "windows") && crate::terminal::insert_key_down();
					tracing::info!(
						"[输入] 收到 Event::Copy{}",
						if insert_copy { "（Ctrl+Insert）" } else { "" }
					);
					self.user_tried_remote_copy = true;
					self.copy_attempt_at = Some(std::time::Instant::now());
					if insert_copy {
						self.inject_clipboard_combo(RdpKey::Insert, "Ctrl+Insert");
					} else {
						self.send_copy_to_remote(false);
					}
				},
				egui::Event::Cut if !dialog_open => {
					// Windows 上 Shift+Delete 会被 egui-winit 也当成「剪切」事件
					// （`is_cut_command` 认 `shift + Key::Delete`），它要的是
					// 「永久删除 / 前向删除」，不是剪切。这里放行给下面的焦点
					// 门控，由第二趟按原始 Delete 键转发（见下面 `Event::Cut if ...`）。
					if is_shift_delete_cut(live_modifiers, cfg!(target_os = "windows")) {
						tracing::debug!(
							"[输入] 收到 Shift+Delete 的 Cut：按原始组合转发，不当剪切"
						);
						continue;
					}
					// Ctrl/⌘+Shift+X：同 Copy，保留 Shift 按原组合转发，不注入 Ctrl+X。
					if is_shift_clipboard_shortcut(live_modifiers) {
						tracing::debug!("[输入] 收到 Shift 组合的 Cut：保留 Shift 交给下方");
						continue;
					}
					tracing::info!("[输入] 收到 Event::Cut");
					self.user_tried_remote_copy = true;
					self.copy_attempt_at = Some(std::time::Instant::now());
					self.send_copy_to_remote(true);
				},
				// 其余事件要焦点，交给下面那趟
				_ => {},
			}
		}

		// **焦点门控不能「一刀切」**。
		//
		// 原来这里是无条件 `if !has_focus { return }`：只要画布不是焦点控件，
		// 后面所有按键（包括 Ctrl+C / Ctrl+X / 打字 / 方向键）**全部就地丢弃**，
		// 日志里一条都没有。真机日志证实了这个形态：全天没有一条
		// `Event::Copy`（Cmd+C 才产出它），用户按的是 **Ctrl+C**——
		// 那是普通按键事件，画布没焦点就被静默吃掉，远端自然一次广播都不来，
		// 用户看到的就是「远端 Ctrl+C 毫无反应」。
		//
		// 现在的判据：画布有焦点，或**指针正停在远端画面上**。
		// 指针在画面上是「我要操作远端」最强的意图信号，这时按键一律转发。
		// 反过来的情形（光标在左侧主机列表、在搜索框里打字）指针不在画面上，
		// 照旧不转发，不会把字母漏给远端。
		let hovering =
			pointer_in_canvas && (response.hovered() || response.is_pointer_button_down_on());
		if !response.has_focus() && !hovering {
			tracing::debug!("[输入] 按键被焦点门控丢弃（画布未聚焦且指针不在画面上）");
			return;
		}

		// 大小写切换不经过 egui 事件（egui 没有 CapsLock 变体）：
		// 由 [`caps_lock`] 在应用层捕获后记下待转发次数，这里补发按下/抬起。
		// 放在焦点门控之后、且要求本窗口是活动窗口：焦点在本地输入框
		// 或别的窗口时按 CapsLock 不该切到远端。
		let toggles = caps_lock::take_toggles();
		if toggles > 0 && !dialog_open && ui.ctx().input(|input| input.focused) {
			tracing::info!("[输入] CapsLock 切换 {toggles} 次 → 转发到远端");
			for _ in 0..toggles {
				self.session.send_input(key_event(RdpKey::CapsLock, true));
				self.session.send_input(key_event(RdpKey::CapsLock, false));
			}
		}

		// 焦点锁：Tab / 方向键 / Esc 不再被 egui 拿去遍历控件或取消焦点。
		// 不锁的话远端收不到这几个键——对 Windows 桌面来说 Tab 是刚需。
		ui.ctx().memory_mut(|memory| {
			memory.set_focus_lock_filter(
				response.id,
				egui::EventFilter {
					tab: true,
					horizontal_arrows: true,
					vertical_arrows: true,
					escape: true,
				},
			);
		});

		let events = ui.ctx().input(|input| input.events.clone());
		// 剪贴板组合（Cmd/Ctrl+V、macOS 的 Cmd+C/Cmd+X）由上面那段专门处理
		// （同步剪贴板 + 按节拍注入按键），这里不再把裸键发给远端——
		// 否则远端会多粘一次 / 粘出字面的 `v`。
		//
		// **其余组合键照常转发**，包括 macOS 的 Cmd+字母：Cmd 在转发层映射成
		// Control（见 `rdp_key_for_forwarding`），⌘S 到远端就是 Ctrl+S。
		// 之前 `should_forward_bare_key` 把「Cmd 按着」整个挡掉，只剩 Cmd+C/V
		// 因剪贴板专用路径能走——用户按 ⌘S / ⌘A / ⌘Z 全无反应。
		// **焦点门控诊断**：Cmd+V 走不通时，先分清是「事件没来」还是
		// 「事件来了被吃掉」。这一行能直接告出答案。
		// 每帧都会调用，用 debug 免得刷屏；
		// 真正有情况的是下面 Paste / Copy 分支里的 info。
		tracing::debug!("[输入] 本帧 {} 个 egui 事件", events.len());
		let mut live_modifiers = ui.ctx().input(|input| input.modifiers);
		for event in events {
			if let egui::Event::ModifiersChanged(modifiers) = &event {
				live_modifiers = *modifiers;
				continue;
			}
			// **任何键盘事件都记一条**——用来判定「按键有没有到 egui」。
			// 同上一趟，压在 DEBUG（每键一条，INFO 会刷屏）。
			if let egui::Event::Key { key, pressed, .. } = &event {
				tracing::debug!("[输入] 有焦点时收到按键 {key:?} pressed={pressed}");
			}
			match event {
				// 对话框打开时，剪贴板事件与按键都归本地表单，不碰远端
				egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut if dialog_open => {},
				// Cmd+V：**egui-winit 在这里直接 return 了**——它只产出
				// `Event::Paste`，不会再发对应的 `Event::Key`。
				// 也就是说「V」这个按键**根本到不了远端**，光同步剪贴板内容
				// 是不够的：远端收到的是「剪贴板里有新内容」，但没人告诉它
				// 「现在粘贴」。所以这里必须补发一个 Ctrl+V。
				//
				// 这与 Windows 自带 mstsc 的行为一致：它也在连接前问一次
				// 要不要映射剪贴板，勾了之后 Cmd/Ctrl+V 才是"直连两端"的。
				// 剪贴板三者已在上面处理过（不受焦点门控约束）
				egui::Event::Cut
					if is_shift_delete_cut(live_modifiers, cfg!(target_os = "windows")) =>
				{
					// Shift+Delete：egui-winit 把 Delete 的**按下**事件吞成了
					// `Event::Cut`（`Delete` 抬起仍会作为 `Key` 事件到达，照常
					// 转发）。这里补发 Delete 按下，远端看到的就是真正的
					// Shift+Delete——资源管理器=永久删除、编辑器=前向删除。
					tracing::info!("[输入] Shift+Delete → 补发 Delete 按下（不注入 Ctrl+X）");
					self.session.send_input(InputEvent::Key {
						key: RdpKey::Delete,
						down: true,
						repeat: false,
					});
				},
				// 带 Shift 的剪贴板事件（Ctrl/⌘+Shift+C/X/V）：egui-winit 也把它们
				// 吞成了 Copy/Cut/Paste 事件，这里按原组合处理：
				// - C/X：物理 Ctrl/Shift 已由普通转发按住，补主键点按即可；
				// - V：仍先同步剪贴板内容，只把注入的键换成 Ctrl+Shift+V。
				egui::Event::Copy if is_shift_clipboard_shortcut(live_modifiers) => {
					tracing::info!("[输入] Ctrl/Cmd+Shift+C → 按原始组合转发");
					self.forward_key_tap(RdpKey::C);
				},
				egui::Event::Cut if is_shift_clipboard_shortcut(live_modifiers) => {
					tracing::info!("[输入] Ctrl/Cmd+Shift+X → 按原始组合转发");
					self.forward_key_tap(RdpKey::X);
				},
				egui::Event::Paste(_) if is_shift_clipboard_shortcut(live_modifiers) => {
					tracing::info!("[输入] Ctrl/Cmd+Shift+V → 同步剪贴板并保留 Shift 粘贴");
					self.paste_clipboard_to_remote(true);
				},
				egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut => {},
				egui::Event::Key { .. } if dialog_open => {},
				egui::Event::Key {
					key,
					physical_key,
					pressed,
					repeat,
					modifiers,
					..
				} => {
					// Cmd 按着（或 Ctrl+V 粘贴）时不要把裸键发过去，
					// 否则远端会多收一次按键（见 `should_forward_key`）
					if !should_forward_key(modifiers, key, physical_key) {
						continue;
					}
					// 独立窗口里 F11 是「切全屏」的快捷键，被本机消费掉，
					// **不能再发给远端**——否则远端也会跟着进一次全屏
					if self.detached && physical_key.unwrap_or(key) == egui::Key::F11 {
						continue;
					}
					// **Ctrl+C / Ctrl+X 也算「复制意图」**：Windows 习惯的用户
					// 按的是 Ctrl 而不是 Cmd，这条路径不走 `Event::Copy`，
					// 于是「远端没广播」的诊断永远不会触发——用户只看到
					// 「什么都没发生」。这里补记意图，让它和 Cmd+C 一样能被提示。
					let physical = physical_key.unwrap_or(key);
					if pressed
						&& !repeat && (modifiers.ctrl || modifiers.command)
						&& matches!(physical, egui::Key::C | egui::Key::X)
					{
						self.user_tried_remote_copy = true;
						self.copy_attempt_at = Some(std::time::Instant::now());
					}
					// 优先物理键：它按位置给键、忽略键盘布局，正是远端要的。
					// macOS 的 Cmd 在这里映射成 Control（⌘S → 远端 Ctrl+S）。
					if let Some(key) = rdp_key_for_forwarding(physical_key.unwrap_or(key)) {
						self.session.send_input(InputEvent::Key {
							key,
							down: pressed,
							repeat,
						});
					}
				},
				egui::Event::PointerButton {
					pos,
					button,
					pressed,
					..
				} => {
					self.pointer_button(image_rect, pos, button, pressed, clip);
				},
				// 滚轮跟着指针走。上面那道门控只要求「有焦点**或**指针在画面上」，
				// 而画布拿着焦点时，指针完全可以停在设置窗口上——那种情况把
				// 滚轮转给远端，就成了「设置窗口在滚，远端桌面也跟着滚」。
				// `response.hovered()` 会看层序，被窗口盖住时为 false。
				egui::Event::MouseWheel { unit, delta, .. } if hovering => {
					self.mouse_wheel(unit, delta);
				},
				_ => {},
			}
		}
	}

	/// 转发鼠标按键，并维护「远端按着哪些键」。
	///
	/// 按下的前提是指针在画面内；**抬起无条件转发**（只要这一键是我们按下的），
	/// 否则拖到画面外松手，远端会一直保持按住。
	fn pointer_button(
		&mut self,
		image_rect: egui::Rect,
		pos: egui::Pos2,
		button: egui::PointerButton,
		pressed: bool,
		clip: Option<egui::Rect>,
	) {
		let Some(button) = rdp_button(button) else {
			return;
		};
		let slot = button_slot(button);

		if pressed {
			if !image_rect.contains(pos) || clip.is_some_and(|clip| !clip.contains(pos)) {
				return;
			}
		} else if !self.remote_buttons[slot] {
			// 不是我们按下的（比如用户在侧边栏点了右键），不要替它抬起
			return;
		}

		let Some((x, y)) = desktop_pos(image_rect, self.frame_size, pos) else {
			return;
		};
		self.remote_buttons[slot] = pressed;
		self.last_pointer = Some((x, y));
		self.session.send_input(InputEvent::PointerButton {
			button,
			down: pressed,
			x,
			y,
		});
	}

	/// 转发滚轮。
	///
	/// 触控板的位移是连续的，一帧往往不到一格，所以先攒再发（见 [`drain_notches`]）。
	/// 坐标用最后一次发过的位置——滚轮事件本身不带位置。
	fn mouse_wheel(&mut self, unit: egui::MouseWheelUnit, delta: egui::Vec2) {
		self.wheel_accum += wheel_delta_in_notches(unit, delta);
		let (notches, remainder) = drain_notches(self.wheel_accum);
		self.wheel_accum = remainder;

		let (x, y) = self.last_pointer.unwrap_or((0, 0));
		for (axis, notches) in [
			(WheelAxis::Horizontal, notches.0),
			(WheelAxis::Vertical, notches.1),
		] {
			if notches == 0 {
				continue;
			}
			self.session.send_input(InputEvent::Wheel {
				axis,
				// 格数换成 Windows 的 120 单位；一次滚轮最多几十格，不会溢出
				delta: (notches * i32::from(WHEEL_DELTA)) as i16,
				x,
				y,
			});
		}
	}
}

/// 本机指针是否还落在远端画面上。
///
/// 指针移出画面时远端光标就该跟着消失、本机光标该回来。`pos` 为 `None`
/// 表示指针根本不在窗口上（比如用户切到了别的应用），同样按「不在画面上」处理。
///
/// **用画面矩形而不是响应对象的 `hovered()`**：铺满缩放下画面比面板还大、
/// 被裁掉的部分仍在 `image_rect` 里，而拖拽时 `hovered()` 又可能为假——
/// 只有拿指针实际位置和绘制矩形求交才准。
fn pointer_over_desktop(image_rect: egui::Rect, pos: Option<egui::Pos2>) -> bool {
	pos.is_some_and(|pos| image_rect.contains(pos))
}

/// 把界面坐标换算成远端桌面坐标。
///
/// 画面是等比缩放之后**居中**绘制的（铺满时是放大后居中、被面板裁掉四周），
/// 所以必须按 `image_rect` 与桌面尺寸的**比例**反算；直接用缩放比会漏掉
/// 居中偏移，画面越偏离中心点击偏得越多。
///
/// 两侧长度都是「逻辑点」，Retina 的倍率天然抵消，不必手动除——这一点对
/// 四档缩放都成立：不管画面是被缩小、放大还是裁切，换算只看 `image_rect`
/// 与桌面尺寸的对应关系。
///
/// 超出画面的位置**夹到边界**而不是丢弃——拖选到边缘时不该中断输入。
fn desktop_pos(
	image_rect: egui::Rect,
	frame_size: [u32; 2],
	pos: egui::Pos2,
) -> Option<(u16, u16)> {
	let [width, height] = frame_size;
	let size = image_rect.size();
	if width == 0 || height == 0 || size.x <= 0.0 || size.y <= 0.0 {
		return None;
	}

	// 桌面尺寸理论上可能超过 u16（RDP 坐标是 16 位），夹住以防溢出
	let max_x = (width - 1).min(u32::from(u16::MAX)) as f32;
	let max_y = (height - 1).min(u32::from(u16::MAX)) as f32;

	let relative_x = (pos.x - image_rect.min.x) / size.x;
	let relative_y = (pos.y - image_rect.min.y) / size.y;

	let x = (relative_x * width as f32).clamp(0.0, max_x);
	let y = (relative_y * height as f32).clamp(0.0, max_y);
	Some((x.round() as u16, y.round() as u16))
}

/// 从本帧原始事件中提取要转发的桌面坐标，保留帧内中间轨迹并按相邻去重。
///
/// `last_pointer` 是上一帧最后发出的坐标：同一桌面像素的连续事件不发第二条，
/// 避免高刷鼠标把输入队列灌满；但帧内 A → B → A 这样的折返会逐条保留，
/// 由会话线程按原顺序注入。
fn pointer_move_coords(
	events: &[egui::Event],
	image_rect: egui::Rect,
	frame_size: [u32; 2],
	clip: Option<egui::Rect>,
	last_pointer: Option<(u16, u16)>,
) -> Vec<(u16, u16)> {
	let mut coords = Vec::new();
	let mut prev = last_pointer;
	for event in events {
		let egui::Event::PointerMoved(pos) = *event else {
			continue;
		};
		if !image_rect.contains(pos) || clip.is_some_and(|clip| !clip.contains(pos)) {
			continue;
		}
		let Some(coord) = desktop_pos(image_rect, frame_size, pos) else {
			continue;
		};
		if prev == Some(coord) {
			continue;
		}
		prev = Some(coord);
		coords.push(coord);
	}
	coords
}

/// 把 egui 的滚轮位移换算成**格**（可以是小数）。
///
/// 轴向与正负都沿用 egui 的约定：`+y` 表示内容下移，也就是向上滚。
/// 这恰好与 Windows `WHEEL_DELTA` 的正方向一致，不需要翻转——
/// egui-winit 也没有翻转（`LineDelta` 原样透传）。
fn wheel_delta_in_notches(unit: egui::MouseWheelUnit, delta: egui::Vec2) -> egui::Vec2 {
	match unit {
		egui::MouseWheelUnit::Line => delta,
		egui::MouseWheelUnit::Point => delta / POINTS_PER_WHEEL_NOTCH,
		egui::MouseWheelUnit::Page => delta * NOTCHES_PER_WHEEL_PAGE,
	}
}

/// 取出累积位移里的整格数，返回 `(整格, 余量)`。
///
/// 触控板一帧的位移常常不足一格，直接四舍五入会把慢速滚动整个吞掉。
/// 把不足一格的部分攒到下一次，慢速滚动也能稳定产生事件。
fn drain_notches(accumulated: egui::Vec2) -> ((i32, i32), egui::Vec2) {
	// `trunc` 向零取整：-0.8 留下 -0.8 的欠账，不会变成 +0.2
	let whole = egui::vec2(accumulated.x.trunc(), accumulated.y.trunc());
	((whole.x as i32, whole.y as i32), accumulated - whole)
}

/// 本地剪贴板轮询间隔。
///
/// 系统没有「剪贴板变了」的推送事件，只能定时读。0.5 秒是权衡：
/// 更短会不停读剪贴板（macOS 上还要过一层 NSPasteboard），
/// 更长则「这边复制完切过去」会觉得慢。
const CLIPBOARD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// 「按了复制但远端没动静」的等待时间。
///
/// 广播是服务端主动发的：正常时从按键到数据落地几十到几百毫秒。
/// 少于 2 秒就下结论会**必然误报**（真机上 Cmd+C 后 200ms 才收到
/// `CB_FORMAT_LIST`），而这条提示只弹一次——误报一次等于把这个
/// 诊断能力彻底废掉。
const COPY_WARN_DELAY: std::time::Duration = std::time::Duration::from_millis(2500);

/// 粘贴时「这批文件刚上报过」的时间窗。
///
/// 窗口内只注入 Ctrl+V、不再重报格式列表——重复上报会把 rdpclip 的
/// 粘贴流程搞坏（见 `last_files_announced_at`）。窗口外则重新上报，
/// 因为远端可能在这期间换了自己的剪贴板内容。
const PASTE_REANNOUNCE_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// 路径 → 要交给远端剪贴板的文件条目（量不到元数据的直接丢掉）。
fn collect_local_files(paths: &[std::path::PathBuf]) -> Vec<daisy_rdp::LocalFile> {
	paths
		.iter()
		.filter_map(|path| {
			let name = path.file_name().map(|n| n.to_string_lossy().into_owned())?;
			let size = std::fs::metadata(path).ok()?.len();
			Some(daisy_rdp::LocalFile {
				name,
				size,
				path: path.clone(),
			})
		})
		.collect()
}

/// 这一轮轮询里，**文本分支还能不能跑**。
///
/// Finder 复制文件时，剪贴板上**同时**有 `public.file-url` 与
/// `public.utf8-plain-text`（实测 arboard 读得到文件名 "probe-ok.png"）。
/// 若文件和文本两条分支都上报，后发的文本格式列表会覆盖先发的文件
/// 格式列表——远端剪贴板变回纯文本，桌面 Ctrl+V 毫无反应。
/// 所以：**剪贴板里有文件对象（哪怕全是被跳过的文件夹）就只报文件**。
///
/// 只有「根本没读到任何文件对象」时才允许报文本，这样复制纯文本
/// 仍然照旧（`readObjectsForClasses:@[NSURL]` 返回空数组的情形）。
fn text_branch_allowed(files: &Option<crate::pasteboard_files::ClipboardFiles>) -> bool {
	match files {
		Some(files) => files.paths.is_empty() && files.skipped == 0,
		None => true,
	}
}

/// 剪贴板「已复制」的提示文案：单文件报文件名，多文件只报个数。
///
/// 只说结果。「粘贴时才从远端传输」这类实现细节对用户没有价值，却能把
/// 一行提示撑成两行（用户明确要求删掉）。
fn copied_hint(names: &[String]) -> String {
	match names {
		[one] => format!("已复制 {one}"),
		many => format!("已复制 {} 个文件", many.len()),
	}
}

/// 远端回来的文本值不值得写进系统剪贴板。
///
/// 全是控制字符/空白的「内容」是 rdpclip 的残渣：为了让远端开始监听，
/// 我们会主动上报一条**空文本**格式列表（见 `Clipboard::arm`），
/// 服务端把它装进剪贴板后会再广播回来。真机日志里那条回波是
/// 1 个控制字符（`"\u{3}"`，CF_LOCALE 的残渣），原样写进系统剪贴板
/// 等于把用户刚截的图、刚复制的文件悄悄换掉——用户会以为「剪贴板被清了」。
fn worth_syncing(text: &str) -> bool {
	text.chars().any(|c| !c.is_control() && !c.is_whitespace())
}

/// 要不要补一条「开嗓」的空文本格式列表（见 `Clipboard::arm`）。
///
/// 两条排除：本轮已经上报过别的内容；本地**确实有文件能带过去**
/// （那时补一条空文本会把远端剪贴板顶掉）。
///
/// 这里收的是「真的能带过去的文件」而不是「剪贴板里有没有 URL」，
/// 因为两个坑都出在后者身上：一是 `readObjectsForClasses:@[NSURL]` 在
/// 剪贴板里没有 URL 对象时返回**空数组而不是 nil**（`files` 恒为 `Some`）；
/// 二是剪贴板会挂着**已经被删掉的文件 URL**（复制完再删、或者测试往系统
/// 剪贴板写临时文件又删），`paths` 非空但一个都读不出来。
/// 两版都拿「有没有 URL」判，开嗓一次都没触发过（真机 16:56、16:59 两次）。
fn should_arm(has_transferable_files: bool, announced_now: bool) -> bool {
	!has_transferable_files && !announced_now
}

/// 远端文件在本机的中转目录。
///
/// **不是「下载」目录**（2026-11-17 用户反馈）：远端按一次 Ctrl+C，
/// 文件就无声无息堆进「下载」，用户既没要求也不想要。
/// RDP 的文件通道只能按字节取，没有「先给个链接、要用再拉」的机制，
/// 所以字节总得落盘一次——那就落在系统缓存里，用户目录一个文件都不多。
///
/// 用户在 Finder 里 Cmd+V 仍然是把这份文件**复制**到他选定的目录，
/// 文件名保持远端原名。
/// 缓存目录保留多久。
///
/// 不能更短：Finder 粘贴是**复制**，我们收不到「拷完了」的信号——删早了
/// 用户再粘一次就失败（`public.file-url` 指向的文件没了）。
const STAGING_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// 批次目录名就是毫秒时间戳（见 [`batch_dir_name`]），能直接算年龄。
fn batch_age(name: &str) -> Option<std::time::Duration> {
	let created_ms = name.parse::<u64>().ok()?;
	let now_ms = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.ok()?
		.as_millis() as u64;
	Some(std::time::Duration::from_millis(
		now_ms.saturating_sub(created_ms),
	))
}

/// 删掉超过 `max_age` 的缓存批次，返回删掉的条目数。
///
/// 目录按名字里的时间戳判断；根目录下那些散文件是旧版本直接落盘的
/// 遗留（`clear_staging` 只清子目录，永远够不着它们），按 mtime 判断。
fn sweep_expired(root: &std::path::Path, max_age: std::time::Duration) -> usize {
	let Ok(entries) = std::fs::read_dir(root) else {
		return 0;
	};
	let mut removed = 0;
	for entry in entries.flatten() {
		let path = entry.path();
		let is_dir = path.is_dir();
		let name = entry.file_name().to_string_lossy().into_owned();
		let stale = if is_dir {
			batch_age(&name).is_some_and(|age| age > max_age)
		} else {
			entry
				.metadata()
				.and_then(|meta| meta.modified())
				.ok()
				.and_then(|at| at.elapsed().ok())
				.is_some_and(|age| age > max_age)
		};
		if !stale {
			continue;
		}
		let ok = if is_dir {
			std::fs::remove_dir_all(&path).is_ok()
		} else {
			std::fs::remove_file(&path).is_ok()
		};
		if ok {
			removed += 1;
		}
	}
	removed
}

/// 启动后清一次过期缓存（每个进程只跑一次）。
///
/// 为什么需要：远端复制 → 落盘 → 挂 `file-url`，文件就得一直留着，
/// 因为 Finder 什么时候粘贴我们不知道。正常的回收是「下次复制时整批
/// 替换」，可用户要是复制了一个大文件又再也没复制过，这份数据就会
/// 一直躺在缓存里。这里按 24 小时兜底，避免长期不用时白白占着几个 GB。
fn sweep_stale_staging() {
	static ONCE: std::sync::Once = std::sync::Once::new();
	ONCE.call_once(|| {
		let removed = sweep_expired(&staging_root(), STAGING_MAX_AGE);
		if removed > 0 {
			tracing::info!("[剪贴板] 已清理 {removed} 个过期缓存条目（超过 24 小时）");
		}
	});
}

fn staging_root() -> std::path::PathBuf {
	// 平台各自的「应用缓存」目录——不能硬编码 macOS 的 ~/Library/Caches：
	// Windows 上那会拼出 `C:\Users\x\Library\Caches\...` 这种非标准路径，
	// 既不在系统缓存里、也可能因权限/策略写不进去，落盘失败就红字。
	#[cfg(target_os = "macos")]
	{
		let home = std::env::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
		home.join("Library")
			.join("Caches")
			.join("Daisy")
			.join("clipboard")
	}
	#[cfg(target_os = "windows")]
	{
		// %LOCALAPPDATA%\Daisy\clipboard（本地缓存，不漫游、不进「下载」）。
		// 拿不到环境变量时退回系统临时目录，绝不用当前目录污染工作区。
		std::env::var_os("LOCALAPPDATA")
			.map(std::path::PathBuf::from)
			.or_else(|| std::env::temp_dir().parent().map(std::path::PathBuf::from))
			.unwrap_or_else(std::env::temp_dir)
			.join("Daisy")
			.join("clipboard")
	}
	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	{
		std::env::temp_dir().join("Daisy").join("clipboard")
	}
}

/// 清掉中转目录里的旧批次。
///
/// 剪贴板同一时刻只挂得下一批文件，旧的那批已经没人能粘了；
/// 留着只会在缓存里越攒越多。顺带保证「上一轮崩在写入中途」留下的
/// 半截目录不会混进这一批。
fn clear_staging(root: &std::path::Path) {
	let Ok(entries) = std::fs::read_dir(root) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			let _ = std::fs::remove_dir_all(&path);
		}
	}
}

/// 这一批的子目录名：时间戳，跨进程也不重样。
fn batch_dir_name() -> String {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|elapsed| elapsed.as_millis().to_string())
		.unwrap_or_else(|_| "0".to_string())
}

/// 为「挂剪贴板」落盘：文件名必须和远端一模一样。
///
/// 每批一个独立子目录，所以**跨批永远不会重名**，不需要 ` (1)` 这类后缀；
/// 同一批里真撞名（远端两个不同目录下的同名文件）才加序号，
/// 那属于没法两全的情况。
/// 剪贴板横幅的统一外观：抬起层底色 + 细描边 + 小圆角。
fn banner_frame(tokens: &design::Tokens) -> egui::Frame {
	egui::Frame::NONE
		.fill(tokens.bg_raised)
		.stroke(egui::Stroke::new(1.0, tokens.border))
		.corner_radius(6.0)
		.inner_margin(egui::Margin::symmetric(10, 6))
}

fn save_for_clipboard(
	dir: &std::path::Path,
	name: &str,
	data: &[u8],
) -> std::io::Result<std::path::PathBuf> {
	std::fs::create_dir_all(dir)?;
	save_into(dir, name, data)
}

/// 往目录里写一个文件，**重名加序号**（`a.txt` → `a (1).txt`）。
///
/// 名字是**净化过**的：远端来的文件名可能有路径分隔符（恶意或笔误），
/// 直接拼路径会写到目录之外——按文件名处理。
///
/// 序号只在「同一批里真有两个同名文件」时才出现：跨批已经由
/// [`staging_root`] 的子目录隔开了，用户粘出来永远是远端原名。
fn save_into(
	downloads: &std::path::Path,
	name: &str,
	data: &[u8],
) -> std::io::Result<std::path::PathBuf> {
	std::fs::create_dir_all(downloads)?;

	// 取出纯文件名（去掉远端可能带的任何目录成分）
	let safe_name = name
		.rsplit(['\\', '/'])
		.next()
		.filter(|s| !s.is_empty() && *s != "." && *s != "..")
		.unwrap_or("未命名");

	let mut target = downloads.join(safe_name);
	// 同名且内容完全一致 → 复用已有文件，**不**产生 ` (1)`。
	//
	// 真机反馈：反复复制同一批文件后，下载目录里堆出
	// `hosts (1) (2) (3)`，再把这些文件粘回远端，名字就带着序号了。
	// 用户眼里「粘贴把文件名改了」，实际上是我们在落盘时改了名。
	// 内容一样就没必要留第二份；内容不同仍然加序号（绝不覆盖用户的文件）。
	if target.exists()
		&& std::fs::read(&target)
			.map(|existing| existing == data)
			.unwrap_or(false)
	{
		return Ok(target);
	}

	let mut index = 1;
	// 重名不覆盖：加 " (1)"、" (2)" 序号
	while target.exists() {
		let stem = std::path::Path::new(safe_name)
			.file_stem()
			.map(|s| s.to_string_lossy().into_owned())
			.unwrap_or_else(|| safe_name.to_owned());
		let ext = std::path::Path::new(safe_name)
			.extension()
			.map(|s| format!(".{}", s.to_string_lossy()));
		target = match ext {
			Some(ext) => downloads.join(format!("{stem} ({index}){ext}")),
			None => downloads.join(format!("{stem} ({index})")),
		};
		index += 1;
	}

	std::fs::write(&target, data)?;
	Ok(target)
}

/// Cmd/Ctrl 按着时，**不要**把这个按键当裸键转发给远端。
///
/// macOS 上 Cmd 是一个真实的 `Event::Key`，所以 Cmd+V 会依次产出
/// `Cmd↓`、`V↓`、`V↑`、`Cmd↑`——其中那个 `V` 若照常转发，
/// 远端 Windows 里就会**粘出字面的字母 v**。
///
/// 实测现象与日志（第二十四轮）：
/// ```
/// 09:57:56.104  [输入] 兜底捕获 Cmd/Ctrl+V      ← 走粘贴通道
/// 09:57:56.104  [输入] 收到按键 V pressed=true   ← 同一个 V 又被转发
/// 09:57:56.135  [剪贴板] 注入第 1 步 ControlLeft↓  ← 我们补发的 Ctrl+V
/// ```
/// 一次 Cmd+V 变成了「远端收到裸 v」+「远端收到 Ctrl+V」两件事。
///
/// Cmd+C / Cmd+V / Cmd+X 这类由上面那段专门处理
/// （同步剪贴板 + 注入按键），不该再走「转发裸键」这条路。
/// 其他组合键（远端自己的 Ctrl+Alt+Del 等）仍照常转发——
/// 这里只挡 macOS 的 command 修饰，不动 ctrl/shift/alt。
/// 这一下按键是不是「粘贴」组合（Cmd+V 或 Ctrl+V）。
///
/// 用户两个习惯都有：Windows 下按 Ctrl+V，mac 下按 Cmd（外接键盘上
/// 印着 win 键的那个位置）。两条路都得能粘，所以两种修饰键都认。
///
/// **逻辑键与物理键同时认**：中文输入法、非拉丁布局下 `key` 可能
/// 不是 `V`，但 `physical_key` 一定按位置给的是 V——egui-winit 自己
/// 做粘贴判定时也是 `logical_key.or(physical_key)`。
fn is_paste_shortcut(
	modifiers: egui::Modifiers,
	key: egui::Key,
	physical_key: Option<egui::Key>,
) -> bool {
	if !(modifiers.command || modifiers.ctrl) {
		return false;
	}
	key == egui::Key::V || physical_key == Some(egui::Key::V)
}

/// 这个修饰键状态下的 `Event::Cut` 是不是 Windows 的 `Shift+Delete` 产生的。
///
/// egui-winit 在 Windows 上把 `Shift+Delete` 也当作剪切的等价键
/// （`is_cut_command`: `modifiers.shift && Key::Delete`），产出的
/// `Event::Cut` 不带键位信息，真正的 `Delete` 按下事件被吞掉。
/// 判据：Windows 且 Shift 按着、Ctrl/Command 没按——`Ctrl+X` 时 ctrl 与
/// command 都为 true（Windows 上 command 就是 ctrl），Shift+Ctrl+X 也是。
fn is_shift_delete_cut(modifiers: egui::Modifiers, on_windows: bool) -> bool {
	on_windows && modifiers.shift && !modifiers.ctrl && !modifiers.command
}

/// 剪贴板事件（Copy / Cut / Paste）是否是带 Shift 的组合
/// （`Ctrl+Shift+C/X/V`、`⌘+Shift+C/X/V`）。
///
/// egui-winit 判定复制/剪切/粘贴快捷键只看主修饰键（Ctrl/Command），不看
/// Shift——于是 **Ctrl+Shift+V（粘贴为纯文本）**、终端/IDE 的
/// **Ctrl+Shift+C/X** 也被吞成 `Event::Copy/Cut/Paste`。若按常规注入
/// plain Ctrl+C/X/V，Shift 就丢了（远端收到 Ctrl+V 而不是 Ctrl+Shift+V）。
/// 这类组合必须保留原始修饰键，走原样转发/注入。
///
/// 注意 `Shift+Insert`（Windows 的粘贴等价键）：`shift` 按着但
/// ctrl/command 未按，不算「带 Shift 的 Ctrl 组合」，仍走普通粘贴流程。
/// 键盘焦点是否在画布之外的控件上（输入框、下拉框、侧边栏等）。
///
/// 此时本帧的 `Event::Paste` / `Copy` / `Cut` 与按键都属于那个控件；
/// RDP 视图必须让出键盘，否则在新建主机等二级页面里粘贴会把剪贴板发到远端。
fn focus_is_elsewhere(ctx: &egui::Context, canvas_id: egui::Id) -> bool {
	ctx.memory(|memory| memory.focused().is_some_and(|focused| focused != canvas_id))
}

fn is_shift_clipboard_shortcut(modifiers: egui::Modifiers) -> bool {
	modifiers.shift && (modifiers.ctrl || modifiers.command)
}

/// 这一下按键要不要作为普通按键转发给远端。
///
/// 用事件自带的 `modifiers`（不是本帧全局状态）：用户松手很快时，
/// 那一帧的全局修饰键可能已经归零。
///
/// 只有剪贴板组合被挡在通用转发之外：
/// - `Cmd/Ctrl + V`：粘贴路径（同步剪贴板 + 按节拍注入 Ctrl+V），
///   再转发裸 `V` 会粘两遍；Ctrl+V（Windows 习惯）也同样处理。
/// - macOS 的 `Cmd+C` / `Cmd+X`：egui-winit 会转成 `Event::Copy` /
///   `Event::Cut`（不再产出 Key 事件）；这里再兜一层，万一漏成普通 Key
///   也不重复转发。
///
/// **其余全部转发**（含 macOS 的 Cmd+字母）：Cmd 在 [`rdp_key_for_forwarding`]
/// 里映射成 Control，所以 ⌘S → 远端 Ctrl+S。之前把「Cmd 按着」整类挡掉，
/// 导致 ⌘C/⌘V 因剪贴板专用路径能用、而 ⌘S/⌘A/⌘Z 到不了远端
/// （2026-12-29 真机反馈「ctrl+s 传不到远端」）。
///
/// Ctrl+C / Ctrl+X **不挡**（非 command）：远端终端里 Ctrl+C 是中断、
/// Ctrl+X 是剪切，必须照常转发；Windows 习惯按 Ctrl+C/X 也走这里。
fn should_forward_key(
	modifiers: egui::Modifiers,
	key: egui::Key,
	physical_key: Option<egui::Key>,
) -> bool {
	if is_paste_shortcut(modifiers, key, physical_key) {
		return false;
	}
	// Ctrl+Alt+Delete 是 Windows 的安全注意序列：按产品约定它只作用本机、
	// 不透传到远端；远端只能从「组合键」菜单显式发送。
	if is_secure_attention_key(modifiers, key, physical_key) {
		return false;
	}
	if modifiers.command {
		let physical = physical_key.unwrap_or(key);
		if matches!(physical, egui::Key::C | egui::Key::X) {
			return false;
		}
	}
	true
}

/// 这一下按键是否是安全注意序列 `Ctrl+Alt+Delete`（含 macOS 的
/// `Cmd+Option+Delete`：转发层会把 Cmd 映射成远端 Ctrl）。
///
/// 本机物理键盘上的这组键只作用本机，不转发给远端；跨平台拦截是为了
/// 让 macOS 客户端也遵循同一约定（Windows 上本机系统本来就会先截获）。
fn is_secure_attention_key(
	modifiers: egui::Modifiers,
	key: egui::Key,
	physical_key: Option<egui::Key>,
) -> bool {
	let is_delete = key == egui::Key::Delete || physical_key == Some(egui::Key::Delete);
	is_delete && modifiers.alt && (modifiers.ctrl || modifiers.command)
}

/// `egui::Key` → 本层的物理键。
///
/// 调用方优先传 `Event::Key::physical_key`（按**位置**给键、忽略键盘布局），
/// 只有它缺失时才退回逻辑键。退回时要把 Shift 派生出来的字符
/// （`Colon` / `Pipe` / `Questionmark` 这些）映射回它所在的物理键，
/// 否则这些键会整个丢掉。
///
/// egui 没有 CapsLock / NumLock / PrintScreen / Pause / 菜单键的变体，
/// 它们不走 [`rdp_key`]（CapsLock 由 [`crate::caps_lock`] 在应用层转发）；
/// 小键盘也与主键盘数字共用变体，无法区分。
fn rdp_key(key: egui::Key) -> Option<RdpKey> {
	use RdpKey as R;
	Some(match key {
		// ---- 字母 ----
		egui::Key::A => R::A,
		egui::Key::B => R::B,
		egui::Key::C => R::C,
		egui::Key::D => R::D,
		egui::Key::E => R::E,
		egui::Key::F => R::F,
		egui::Key::G => R::G,
		egui::Key::H => R::H,
		egui::Key::I => R::I,
		egui::Key::J => R::J,
		egui::Key::K => R::K,
		egui::Key::L => R::L,
		egui::Key::M => R::M,
		egui::Key::N => R::N,
		egui::Key::O => R::O,
		egui::Key::P => R::P,
		egui::Key::Q => R::Q,
		egui::Key::R => R::R,
		egui::Key::S => R::S,
		egui::Key::T => R::T,
		egui::Key::U => R::U,
		egui::Key::V => R::V,
		egui::Key::W => R::W,
		egui::Key::X => R::X,
		egui::Key::Y => R::Y,
		egui::Key::Z => R::Z,

		// ---- 主键盘数字（egui 不区分小键盘）----
		egui::Key::Num0 => R::Digit0,
		egui::Key::Num1 => R::Digit1,
		egui::Key::Num2 => R::Digit2,
		egui::Key::Num3 => R::Digit3,
		egui::Key::Num4 => R::Digit4,
		egui::Key::Num5 => R::Digit5,
		egui::Key::Num6 => R::Digit6,
		egui::Key::Num7 => R::Digit7,
		egui::Key::Num8 => R::Digit8,
		egui::Key::Num9 => R::Digit9,

		// ---- 符号。物理键优先，下面几个 Shift 派生的字符是退回逻辑键时的兜底 ----
		egui::Key::Backtick => R::Backtick,
		egui::Key::Minus => R::Minus,
		egui::Key::Equals | egui::Key::Plus => R::Equals,
		egui::Key::OpenBracket | egui::Key::OpenCurlyBracket => R::OpenBracket,
		egui::Key::CloseBracket | egui::Key::CloseCurlyBracket => R::CloseBracket,
		egui::Key::Backslash | egui::Key::Pipe => R::Backslash,
		egui::Key::Semicolon | egui::Key::Colon => R::Semicolon,
		egui::Key::Quote => R::Quote,
		egui::Key::Comma => R::Comma,
		egui::Key::Period => R::Period,
		egui::Key::Slash | egui::Key::Questionmark => R::Slash,
		egui::Key::IntlBackslash => R::IntlBackslash,

		// ---- 编辑键 ----
		egui::Key::Enter => R::Enter,
		egui::Key::Escape => R::Escape,
		egui::Key::Tab => R::Tab,
		egui::Key::Backspace => R::Backspace,
		egui::Key::Space => R::Space,

		// ---- 导航 ----
		egui::Key::Insert => R::Insert,
		egui::Key::Delete => R::Delete,
		egui::Key::Home => R::Home,
		egui::Key::End => R::End,
		egui::Key::PageUp => R::PageUp,
		egui::Key::PageDown => R::PageDown,
		egui::Key::ArrowUp => R::ArrowUp,
		egui::Key::ArrowDown => R::ArrowDown,
		egui::Key::ArrowLeft => R::ArrowLeft,
		egui::Key::ArrowRight => R::ArrowRight,

		// ---- 功能键（egui 到 F35，我们只到 F24）----
		egui::Key::F1 => R::F1,
		egui::Key::F2 => R::F2,
		egui::Key::F3 => R::F3,
		egui::Key::F4 => R::F4,
		egui::Key::F5 => R::F5,
		egui::Key::F6 => R::F6,
		egui::Key::F7 => R::F7,
		egui::Key::F8 => R::F8,
		egui::Key::F9 => R::F9,
		egui::Key::F10 => R::F10,
		egui::Key::F11 => R::F11,
		egui::Key::F12 => R::F12,
		egui::Key::F13 => R::F13,
		egui::Key::F14 => R::F14,
		egui::Key::F15 => R::F15,
		egui::Key::F16 => R::F16,
		egui::Key::F17 => R::F17,
		egui::Key::F18 => R::F18,
		egui::Key::F19 => R::F19,
		egui::Key::F20 => R::F20,
		egui::Key::F21 => R::F21,
		egui::Key::F22 => R::F22,
		egui::Key::F23 => R::F23,
		egui::Key::F24 => R::F24,

		// ---- 修饰键 ----
		egui::Key::ShiftLeft => R::ShiftLeft,
		egui::Key::ShiftRight => R::ShiftRight,
		egui::Key::ControlLeft => R::ControlLeft,
		egui::Key::ControlRight => R::ControlRight,
		egui::Key::AltLeft => R::AltLeft,
		egui::Key::AltRight => R::AltRight,
		egui::Key::SuperLeft => R::SuperLeft,
		egui::Key::SuperRight => R::SuperRight,

		// Command / 命令类事件与剩余的键不转发：
		// `Copy` / `Cut` / `Paste` 是 egui 从组合键派生的，真实按键会另发；
		// `BrowserBack` 没有对应的 RDP 扫描码。
		_ => return None,
	})
}

/// 转发按键用的映射：egui 键 → 远端键。
///
/// macOS 上 **Command（⌘）映射为远端 Control**：⌘S → Ctrl+S、⌘A → Ctrl+A、
/// ⌘Z → Ctrl+Z……剪贴板组合（⌘C/⌘V/⌘X）走专用路径不受影响。不这样做的话，
/// Cmd 组合键要么被当成 Win 键发给远端（远端不认），要么被整类丢弃——
/// 真机上表现为「⌘C/⌘V 能用，⌘S 传不到远端」。
///
/// 非 macOS 不动 Super 的语义：那是 Win 键，远端要用它打开开始菜单。
fn rdp_key_for_forwarding(key: egui::Key) -> Option<RdpKey> {
	// 数字键盘的 `+`：egui-winit 把它映射成 `Key::Plus`，而主键盘的 `+` 是
	// `Shift+Equals`（physical_key 为 Equals）。走到这里的 `Plus` 就是小键盘
	// 加号，必须发小键盘扫描码，否则会被当成主键盘 `=` 打出 `=`。
	if key == egui::Key::Plus {
		return Some(RdpKey::NumpadAdd);
	}
	let rdp = rdp_key(key)?;
	#[cfg(target_os = "macos")]
	{
		match rdp {
			RdpKey::SuperLeft => return Some(RdpKey::ControlLeft),
			RdpKey::SuperRight => return Some(RdpKey::ControlRight),
			_ => {},
		}
	}
	Some(rdp)
}

/// `egui::PointerButton` → 本层的鼠标按键。
///
/// 侧键（`Extra1` / `Extra2`）RDP 要另外的扩展事件，本步先不发。
fn rdp_button(button: egui::PointerButton) -> Option<RdpPointerButton> {
	match button {
		egui::PointerButton::Primary => Some(RdpPointerButton::Left),
		egui::PointerButton::Secondary => Some(RdpPointerButton::Right),
		egui::PointerButton::Middle => Some(RdpPointerButton::Middle),
		_ => None,
	}
}

/// 鼠标按键在 [`RdpView::remote_buttons`] 里的槽位。
fn button_slot(button: RdpPointerButton) -> usize {
	match button {
		RdpPointerButton::Left => 0,
		RdpPointerButton::Middle => 1,
		RdpPointerButton::Right => 2,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	// ---- 状态栏的链路读数 ----

	/// 带宽按量级换单位：过 1000 kbps 用 Mbps，否则留 kbps。
	///
	/// 状态栏宽度就那一点，`12000 kbps` 要数位数才知道多快。
	#[test]
	fn bandwidth_switches_unit_at_one_mbps() {
		let text = |kbps| {
			LinkStats {
				bandwidth_kbps: Some(kbps),
				fps: None,
			}
			.bandwidth_text()
		};
		assert_eq!(text(1), "1 kbps");
		assert_eq!(text(999), "999 kbps");
		assert_eq!(text(1000), "1.0 Mbps");
		assert_eq!(text(1234), "1.2 Mbps");
		assert_eq!(text(12000), "12.0 Mbps");
	}

	/// 没有样本时显示破折号，而不是 0。
	///
	/// 「0 kbps」会被读成「链路断了」；真实含义是「服务端还没测量」——
	/// xrdp 一类主机全程不测，这个状态是常态。
	#[test]
	fn missing_samples_show_a_dash() {
		let link = LinkStats {
			bandwidth_kbps: None,
			fps: None,
		};
		assert_eq!(link.bandwidth_text(), "—");
		assert_eq!(link.fps_text(), "—");
	}

	/// 帧率取整显示；桌面静止时为 0（RDP 一帧都不发），照实说。
	#[test]
	fn fps_rounds_to_whole_frames() {
		let text = |fps| {
			LinkStats {
				bandwidth_kbps: None,
				fps: Some(fps),
			}
			.fps_text()
		};
		assert_eq!(text(29.6), "30 fps");
		assert_eq!(text(0.0), "0 fps");
	}

	/// 帧率窗口内的帧数按真实经过时长折算。
	///
	/// 窗口被拖长（切走标签页时不重绘）时不能把帧数直接当帧率：
	/// 8 帧 / 4 秒是 2 fps，不是 8 fps。
	#[test]
	fn fps_divides_by_real_elapsed_time() {
		let now = std::time::Instant::now();
		let mut meter = FpsMeter::new();
		meter.window_at = now - Duration::from_secs(4);
		meter.frames = 8;
		meter.record(now);
		let fps = meter.rate().expect("结算后应当有读数");
		assert!((fps - 2.0).abs() < 0.01, "期望 2 fps，实际 {fps}");
		assert_eq!(meter.frames, 1, "触发结算的那一帧要落进新窗口");
	}

	/// 桌面静止（一整拍没有新帧）时报 0，而不是沿用上一次的读数。
	#[test]
	fn idle_desktop_reads_zero_fps() {
		let mut meter = FpsMeter::new();
		meter.window_at = std::time::Instant::now() - Duration::from_secs(2);
		assert_eq!(meter.rate(), Some(0.0));
	}

	/// 窗口没走满之前不给读数——1 帧 ÷ 16ms 会算出 60 fps 的假象。
	#[test]
	fn fps_stays_empty_until_the_window_closes() {
		let mut meter = FpsMeter::new();
		meter.record(std::time::Instant::now());
		assert_eq!(meter.rate(), None);
	}

	// ---- 无人值守输入脚本（冒烟钩子） ----

	/// `;` 分隔、空步忽略、四种步骤都认得。
	#[test]
	fn parses_every_step_kind() {
		let steps =
			parse_script("win+r; ; wait:800; type:cmd; move:10,20; click:12,780; wheel:5,5,-3")
				.unwrap();
		assert_eq!(
			steps,
			vec![
				Step::Chord(vec![RdpKey::SuperLeft, RdpKey::R]),
				Step::Wait(Duration::from_millis(800)),
				Step::Type("cmd".to_owned()),
				Step::Move(10, 20),
				Step::Click(12, 780),
				Step::Wheel(5, 5, -3),
			]
		);
	}

	/// 认不出的键名、坏坐标、非 ASCII 字符都要在解析阶段就报错。
	///
	/// 静默跳过最糟：脚本少一步，验收时只会看到「远端没反应」，
	/// 而真正的原因藏在几十行日志之后。
	#[test]
	fn rejects_bad_scripts() {
		assert!(parse_script("win+nope").is_err());
		assert!(parse_script("move:10").is_err());
		assert!(parse_script("type:中文").is_err());
		assert!(parse_script("wait:soon").is_err());
		assert!(parse_script("   ").is_err());
	}

	/// 组合键的顺序：修饰键先按下、最后**逆序**抬起。
	///
	/// 抬起顺序反了（比如 `ctrl+shift+a` 先松 ctrl）会让远端把中间那一刻
	/// 读成一次单独的按键，偶尔触发意料之外的快捷键。
	#[test]
	fn chord_presses_modifiers_then_releases_in_reverse() {
		let events = chord_events(&[RdpKey::ControlLeft, RdpKey::ShiftLeft, RdpKey::A]);
		let keys: Vec<_> = events
			.iter()
			.map(|event| match event {
				InputEvent::Key { key, down, .. } => (*key, *down),
				_ => panic!("组合键只该产生按键事件"),
			})
			.collect();
		assert_eq!(
			keys,
			vec![
				(RdpKey::ControlLeft, true),
				(RdpKey::ShiftLeft, true),
				(RdpKey::A, true),
				(RdpKey::A, false),
				(RdpKey::ShiftLeft, false),
				(RdpKey::ControlLeft, false),
			]
		);
	}

	/// 组合键菜单的内置项：Ctrl+Alt+Delete 必须按「修饰键按下 → Delete →
	/// 修饰键逆序抬起」注入，远端才会当成一次完整的安全注意序列。
	#[test]
	fn secure_attention_chord_is_ctrl_alt_delete_in_order() {
		let events = chord_events(&[RdpKey::ControlLeft, RdpKey::AltLeft, RdpKey::Delete]);
		let keys: Vec<_> = events
			.iter()
			.map(|event| match event {
				InputEvent::Key { key, down, repeat } => (*key, *down, *repeat),
				_ => panic!("组合键只该产生按键事件"),
			})
			.collect();
		assert_eq!(
			keys,
			vec![
				(RdpKey::ControlLeft, true, false),
				(RdpKey::AltLeft, true, false),
				(RdpKey::Delete, true, false),
				(RdpKey::Delete, false, false),
				(RdpKey::AltLeft, false, false),
				(RdpKey::ControlLeft, false, false),
			]
		);
	}

	/// 敲文本：小写直接按，大写与上档符号自动加 Shift，Shift 用完立刻松开。
	#[test]
	fn typing_inserts_shift_only_where_needed() {
		// "aA!" → a / A / !
		let events = type_events("aA!");
		let keys: Vec<_> = events
			.iter()
			.map(|event| match event {
				InputEvent::Key { key, down, .. } => (*key, *down),
				_ => panic!("敲文本只该产生按键事件"),
			})
			.collect();
		assert_eq!(
			keys,
			vec![
				(RdpKey::A, true),
				(RdpKey::A, false),
				(RdpKey::ShiftLeft, true),
				(RdpKey::A, true),
				(RdpKey::A, false),
				(RdpKey::ShiftLeft, false),
				(RdpKey::ShiftLeft, true),
				(RdpKey::Digit1, true),
				(RdpKey::Digit1, false),
				(RdpKey::ShiftLeft, false),
			]
		);
	}

	/// 自定义组合键文本解析：大小写、空格、F 键、常见别名都要认；
	/// 空串 / 多余加号 / 未知键名要报错而不是静默发出错误组合。
	#[test]
	fn parse_chord_accepts_common_spellings_and_rejects_bad_input() {
		assert_eq!(
			parse_chord("Ctrl+Alt+End"),
			Ok(vec![RdpKey::ControlLeft, RdpKey::AltLeft, RdpKey::End])
		);
		assert_eq!(
			parse_chord(" ctrl + shift + esc "),
			Ok(vec![RdpKey::ControlLeft, RdpKey::ShiftLeft, RdpKey::Escape])
		);
		assert_eq!(parse_chord("win+l"), Ok(vec![RdpKey::SuperLeft, RdpKey::L]));
		assert_eq!(parse_chord("Alt+F4"), Ok(vec![RdpKey::AltLeft, RdpKey::F4]));
		assert_eq!(
			parse_chord("Shift+Page Up"),
			Ok(vec![RdpKey::ShiftLeft, RdpKey::PageUp])
		);
		assert_eq!(parse_chord("F12"), Ok(vec![RdpKey::F12]));
		assert_eq!(
			parse_chord("Ctrl+Alt+Delete"),
			Ok(vec![RdpKey::ControlLeft, RdpKey::AltLeft, RdpKey::Delete]),
			"自定义项也可以写 Ctrl+Alt+Delete"
		);
		assert!(parse_chord("").is_err(), "空组合键应报错");
		assert!(parse_chord("Ctrl++A").is_err(), "多余加号应报错");
		assert!(parse_chord("Ctrl+NotAKey").is_err(), "未知键名应报错");
	}

	/// 认得出验收要用的那些键与字符（`shutdown /l` 全靠这套表）。
	#[test]
	fn key_names_cover_the_acceptance_script() {
		assert_eq!(key_by_name("win"), Some(RdpKey::SuperLeft));
		assert_eq!(key_by_name("Enter"), Some(RdpKey::Enter));
		assert_eq!(key_by_name("s"), Some(RdpKey::S));
		assert_eq!(key_by_name("0"), Some(RdpKey::Digit0));
		assert_eq!(key_by_name("/"), Some(RdpKey::Slash));
		assert_eq!(key_by_name("space"), Some(RdpKey::Space));
		assert_eq!(key_by_name("nosuchkey"), None);
	}

	// ---- 远端分辨率（S8-64） ----

	/// 「跟随窗口」= 可用区域 × 倍率：自动 DPI 传 `pixels_per_point` 得物理像素，
	/// 兼容模式传 1.0 得逻辑点；都夹进 disp 范围并取偶数。
	///
	/// 取偶数是必须的：奇数宽高在部分服务端上会算出半像素偏移，
	/// 整幅画面错半列（表现为右侧一条彩色竖线）。
	#[test]
	fn follow_target_scales_by_factor_and_stays_even() {
		// 自动 DPI（Retina，ppp=2）：1410×897 逻辑点 → 2820×1794 物理像素
		assert_eq!(follow_target(egui::vec2(1410.0, 897.0), 2.0), (2820, 1794));
		assert_eq!(follow_target(egui::vec2(1280.0, 800.0), 2.0), (2560, 1600));
		// 兼容模式 / 普通屏：按逻辑点请求（旧行为）
		assert_eq!(follow_target(egui::vec2(1410.0, 897.0), 1.0), (1410, 896));
		assert_eq!(follow_target(egui::vec2(1280.0, 800.0), 1.0), (1280, 800));
		// 奇数向下取偶
		assert_eq!(follow_target(egui::vec2(801.0, 601.0), 1.0), (800, 600));
		// 太小被夹到下限（仍是偶数）
		assert_eq!(follow_target(egui::vec2(10.0, 10.0), 1.0), (200, 200));
		// 太大被夹到上限（物理像素翻倍后更容易顶到上限）
		assert_eq!(follow_target(egui::vec2(9000.0, 9000.0), 1.0), (8192, 8192));
		assert_eq!(follow_target(egui::vec2(5000.0, 3000.0), 2.0), (8192, 6000));
		// 非法倍率退回 1.0，不让目标变成 0 / NaN
		assert_eq!(
			follow_target(egui::vec2(1280.0, 800.0), f32::NAN),
			(1280, 800)
		);
		assert_eq!(follow_target(egui::vec2(1280.0, 800.0), 0.0), (1280, 800));
	}

	/// 只有「自动（适应本机 DPI）」在高像素密度屏上才把远端 DPI 升到 200。
	///
	/// 兼容模式、固定分辨率一律 100：既能回退到旧行为，也避免给不兑现
	/// DPI 缩放的旧版 Windows / Server 乱发缩放字段。
	#[test]
	fn remote_dpi_only_for_auto_dpi_on_hidpi() {
		// Retina（ppp=2.0）
		assert_eq!(super::desired_remote_dpi(true, false, 2.0), 200);
		// 界面缩放 1.25 后 ppp=2.5，仍算高密度屏
		assert_eq!(super::desired_remote_dpi(true, false, 2.5), 200);
		// 普通屏
		assert_eq!(super::desired_remote_dpi(true, false, 1.0), 100);
		assert_eq!(super::desired_remote_dpi(true, false, 1.0), 100);
		// 兼容模式恒 100（即使 Retina）
		assert_eq!(super::desired_remote_dpi(true, true, 2.0), 100);
		// 固定分辨率恒 100
		assert_eq!(super::desired_remote_dpi(false, false, 2.0), 100);
		// 非法 ppp 不升级
		assert_eq!(super::desired_remote_dpi(true, false, f32::NAN), 100);
	}

	/// 自动 DPI 会话请求物理像素，兼容模式 / 远端 100% 请求逻辑点。
	#[test]
	fn follow_scale_follows_remote_dpi_mode() {
		assert_eq!(super::follow_scale(200, 2.0), 2.0);
		assert_eq!(super::follow_scale(200, 2.5), 2.5);
		assert_eq!(super::follow_scale(100, 2.0), 1.0);
		assert_eq!(super::follow_scale(100, 1.0), 1.0);
		assert_eq!(super::follow_scale(200, f32::NAN), 1.0);
		assert_eq!(super::follow_scale(200, 0.0), 1.0);
	}

	/// Retina 自动 DPI 的整条清晰链路：默认 ppp 下按 avail×ppp 请求，
	/// 「适应窗口」绘制时逻辑尺寸 × ppp 恰好等于远端帧像素（逐设备像素 1:1）。
	#[test]
	fn auto_dpi_fit_maps_remote_frame_one_to_one_on_retina() {
		let avail = egui::vec2(1280.0, 800.0);
		let remote = follow_target(avail, super::follow_scale(200, 2.0));
		assert_eq!(remote, (2560, 1600), "请求的是窗口物理像素");
		let geometry = scale_geometry(
			ScaleMode::Fit,
			1.0,
			f32::from(u16::try_from(remote_zoom_percent(ScaleMode::Fit, 100)).unwrap_or(100))
				/ 100.0,
			egui::vec2(remote.0 as f32, remote.1 as f32),
			avail,
			2.0,
		);
		assert_eq!(geometry.size, avail, "填满可用区域（逻辑点）");
		assert_eq!(
			geometry.size.x * 2.0,
			remote.0 as f32,
			"设备像素数 = 远端帧像素数，1:1 不放大"
		);
		assert_eq!(geometry.size.y * 2.0, remote.1 as f32);
	}

	/// 配置保存后应用层推来的新参数必须真正进到重连用的 `params` 里：
	/// 只换连接身份（主机/端口/账号/代理/剪贴板），宽高与远端 DPI 不动
	/// （那两个是视图按分辨率设置与窗口现算的）。
	#[test]
	fn refresh_identity_updates_connection_fields_only() {
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"刷新参数".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			2.0,
		);
		let width = view.params.width;
		let height = view.params.height;
		let dpi_scale = view.params.dpi_scale;

		let mut fresh = ConnectionParams::new("10.0.0.8", "other", "secret");
		fresh.port = 3390;
		fresh.clipboard = false;
		fresh.proxy = Some(daisy_rdp::RdpProxy {
			kind: daisy_rdp::RdpProxyKind::Socks5,
			host: "127.0.0.1".to_string(),
			port: 7890,
			username: None,
			password: None,
		});
		view.refresh_identity(&fresh);

		assert_eq!(view.params.host, "10.0.0.8");
		assert_eq!(view.params.port, 3390);
		assert_eq!(view.params.user, "other");
		assert_eq!(view.params.password, "secret");
		assert!(!view.params.clipboard);
		assert_eq!(view.params.proxy, fresh.proxy, "代理必须换成新配置");
		assert_eq!(
			(view.params.width, view.params.height),
			(width, height),
			"宽高归视图管，不能被覆盖"
		);
		assert_eq!(view.params.dpi_scale, dpi_scale, "远端 DPI 归视图管");
	}

	/// 首次连接（特别是自适应 DPI）不等用户点缩放就得发出跟随尺寸请求。
	///
	/// `self.avail` 是在 `paint_frame` 里量出来的，而旧代码只在上游的
	/// `queue_follow_resize` 用上一帧的 `avail`（首次是 0），且防抖窗口到期
	/// 后没有重绘驱动 `flush_resolution`：画面于是停在 1280×800 建连尺寸
	/// （远端 200% DPI 下显示出来相当于放大 200%），直到用户碰一下界面触发
	/// 重绘才突然正常。
	#[test]
	fn first_follow_resize_does_not_wait_for_user_interaction() {
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"首次跟随".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			2.0,
		);
		assert_eq!(view.remote_dpi, 200, "Retina 自动 DPI 会话远端按 200% 渲染");
		assert!(view.resolution.follow);
		assert_eq!(view.avail, egui::Vec2::ZERO);
		view.state = ViewState::Live;
		view.resolution.ready = true;
		view.resolution.last_sent = None; // 模拟 DisplayReady 清掉建连尺寸
		let image = egui::ColorImage::new([64, 64], vec![egui::Color32::RED; 64 * 64]);
		view.texture =
			Some(ctx.load_texture("daisy-test-frame", image, egui::TextureOptions::NEAREST));

		ctx.set_pixels_per_point(2.0);
		let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 800.0));
		let input = egui::RawInput {
			screen_rect: Some(screen),
			focused: true,
			..Default::default()
		};
		let mut output = ctx.run_ui(input, |ui| {
			let _ = view.ui(ui);
		});
		output.textures_delta.clear();
		assert!(
			view.avail.x > 0.0 && view.avail.y > 0.0,
			"应量出画布可用区域"
		);
		let expected = follow_target(view.avail, 2.0);
		assert_eq!(
			view.resolution.pending.map(|(size, _)| size),
			Some(expected),
			"首帧就应排上物理像素的跟随请求"
		);
		assert!(
			output.viewport_output[&egui::ViewportId::ROOT].repaint_delay < Duration::MAX,
			"应续一帧到防抖到期，确保请求真的发出去"
		);
	}

	/// 预乘 RGBA 的 u32 零拷贝成 egui Color32 后字节不变（内存序 R,G,B,A）。
	#[test]
	fn color_pixels_keeps_rgba_bytes() {
		let raw = vec![
			u32::from_le_bytes([1, 2, 3, 255]),
			u32::from_le_bytes([200, 100, 50, 255]),
		];
		let colors = super::color_pixels(raw);
		assert_eq!(colors[0].to_array(), [1, 2, 3, 255]);
		assert_eq!(colors[1].to_array(), [200, 100, 50, 255]);
	}

	/// 「缩放」是内容放大倍数：100% 原样，150% 请求缩到 2/3，且往返可逆。
	#[test]
	fn scale_shrinks_the_requested_desktop() {
		// 100% 完全不动（向后兼容）
		assert_eq!(super::scaled_size((1100, 796), 100), (1100, 796));
		// 150% → 缩到 2/3
		assert_eq!(super::scaled_size((1200, 900), 150), (800, 600));
		// 200% → 缩到一半
		assert_eq!(super::scaled_size((1100, 796), 200), (550, 398));
		// 结果仍是偶数、且不低于下限
		assert_eq!(super::scaled_size((300, 300), 500), (200, 200));
		// 逆运算能还原（偶数取整的误差不超过一档）
		assert_eq!(super::unscaled_size((550, 398), 200), (1100, 796));
		assert_eq!(super::unscaled_size((800, 600), 150), (1200, 900));
	}

	/// 「放大」只在适应窗口/铺满时折算远端分辨率；原始大小/自定义
	/// 保持实际分辨率，只放大本机显示尺寸。
	#[test]
	fn zoom_shrinks_remote_only_in_fit_and_fill() {
		assert_eq!(super::remote_zoom_percent(ScaleMode::Fit, 500), 500);
		assert_eq!(super::remote_zoom_percent(ScaleMode::Fill, 300), 300);
		assert_eq!(super::remote_zoom_percent(ScaleMode::Actual, 500), 100);
		assert_eq!(super::remote_zoom_percent(ScaleMode::Custom, 500), 100);
	}

	/// 同一个尺寸不重复入队，已发过的也不入队。
	///
	/// 「跟随窗口」每帧都会重算一次目标；没有这条判断就会每帧重置防抖起点，
	/// 300ms 永远攒不满——**一次请求都发不出去**，界面看着像没反应。
	#[test]
	fn want_ignores_duplicates_and_already_sent_sizes() {
		let mut resolution = Resolution::new((1024, 768));
		assert_eq!(resolution.last_sent, Some((1024, 768)), "初始尺寸即已发出");

		// 与 last_sent 相同：不入队
		resolution.want((1024, 768));
		assert!(resolution.pending.is_none());

		// 新尺寸：入队
		resolution.want((1280, 800));
		assert!(resolution.pending.is_some());

		// 同一尺寸再来一次：保留原计时，不重置
		let first = resolution.pending.expect("刚入队").1;
		std::thread::sleep(std::time::Duration::from_millis(5));
		resolution.want((1280, 800));
		assert_eq!(
			resolution.pending.expect("仍在队列").1,
			first,
			"不能重置防抖起点"
		);

		// 换了尺寸：换成新的目标
		resolution.want((1600, 900));
		assert_eq!(resolution.pending.expect("换了目标").0, (1600, 900));
	}

	/// 主机记录里的分辨率 ↔ 工具栏状态，两头都要对得上。
	/// 两头对不上会各错一半：
	/// - 只存不读：重开还是默认尺寸（用户说的「记不住」）；
	/// - 读了不反查预设：设成 1600×900 的机器重开后下拉显示成「自定义」，
	///   跟上次点的那个预设名对不上，用户以为设置丢了。
	#[test]
	fn resolution_settings_round_trip_through_the_toolbar() {
		use daisy_core::model::Resolution as Stored;

		// 跟随窗口：settings() 带上最近一次目标（FitWindowAt），
		// 落库后下次**建连**直接用它——首帧即正确分辨率，不再跳变
		let state = Resolution::from_settings(Stored::FitWindow, (1280, 800));
		assert!(state.follow, "记录是跟随窗口，工具栏就该显示跟随窗口");
		assert_eq!(
			state.settings(),
			Stored::FitWindowAt {
				width: 1280,
				height: 800
			}
		);

		// 记住了目标的跟随窗口：往返要原样保真
		let remembered = Stored::fit_window_at(2820, 1794).expect("合法尺寸");
		let state = Resolution::from_settings(remembered, (2820, 1794));
		assert!(state.follow);
		assert_eq!(state.settings(), remembered, "跟随目标必须原样往返");

		// 预设：要能反查到预设名，而不是掉进「自定义」
		let fixed = Stored::fixed(1600, 900).expect("合法尺寸");
		let state = Resolution::from_settings(fixed, (1280, 800));
		assert!(!state.follow);
		assert_eq!(state.preset, Some((1600, 900)), "应显示成预设 1600×900");
		assert_eq!(state.settings(), fixed);

		// 非预设的自定义尺寸：保留数值，回头路一致
		let custom = Stored::fixed(1500, 800).expect("合法尺寸");
		let state = Resolution::from_settings(custom, (1280, 800));
		assert!(!state.follow);
		assert_eq!(state.preset, None);
		assert_eq!(state.custom, (1500, 800));
		assert_eq!(state.settings(), custom);

		// 兼容模式（逻辑点 + 本机放大）：与自动 DPI 是两个独立选项，
		// 落库后必须仍回到「兼容模式」，不能悄悄变回自动 DPI
		let state = Resolution::from_settings(Stored::FitWindowCompat, (1410, 896));
		assert!(state.follow && state.compat, "记录是兼容模式");
		assert_eq!(
			state.settings(),
			Stored::FitWindowCompatAt {
				width: 1410,
				height: 896
			}
		);
		let remembered = Stored::fit_window_compat_at(1410, 896).expect("合法尺寸");
		let state = Resolution::from_settings(remembered, (1410, 896));
		assert!(state.follow && state.compat);
		assert_eq!(state.settings(), remembered);
		assert!(!Resolution::from_settings(Stored::FitWindow, (1410, 896)).compat);
	}

	/// 剪贴板提示只说结果：单文件报名字，多文件报个数。
	#[test]
	fn copied_hint_stays_short() {
		assert_eq!(
			copied_hint(&["docker-compose.yml".to_string()]),
			"已复制 docker-compose.yml"
		);
		assert_eq!(
			copied_hint(&["a.txt".to_string(), "b.txt".to_string()]),
			"已复制 2 个文件"
		);
		assert!(
			!copied_hint(&["a.txt".to_string()]).contains("粘贴"),
			"提示里不该再出现实现细节（用户明确要求删掉）"
		);
	}

	/// **回归**：显示通道没就绪前不许发分辨率请求。
	///
	/// 真实反馈：刚连上时常看到「RDP 图形初始化失败：disp 通道还没连上，
	/// 无法调整分辨率」，过一会又自己消失。原因是「跟随窗口」的首次请求
	/// 必然早于 disp 通道就绪，发出去只会换回一条错误。
	#[test]
	fn resize_request_waits_for_display_channel() {
		let mut resolution = Resolution::new((1280, 800));
		resolution.follow = true;
		// 入队一个明显不同的尺寸，并假装防抖已经过去
		resolution.pending = Some((
			(1800, 1314),
			std::time::Instant::now()
				.checked_sub(std::time::Duration::from_secs(1))
				.expect("能回退一秒"),
		));

		// 通道没就绪：一个都不许发，且请求必须留在队列里
		assert_eq!(
			resolution.take_ready_request(),
			None,
			"通道没就绪就发，只会换回一条「图形初始化失败」的红字"
		);
		assert!(resolution.pending.is_some(), "请求要留着，等通道就绪再发");

		// 就绪之后同一帧就能发出去
		resolution.ready = true;
		assert_eq!(resolution.take_ready_request(), Some((1800, 1314)));
		assert_eq!(
			resolution.last_sent,
			Some((1800, 1314)),
			"发出后要记住，避免每帧重发"
		);
		assert_eq!(resolution.take_ready_request(), None, "同一个尺寸不重发");

		// 防抖窗口内仍然不发
		resolution.pending = Some(((1600, 900), std::time::Instant::now()));
		assert_eq!(resolution.take_ready_request(), None, "防抖没过不能发");
	}

	/// **回归**：通道就绪后必须能重发「跟随窗口」的首次请求。
	///
	/// 真实链路踩到的：连接时 follow 立刻入队，但那会儿 disp 还没连上，
	/// 请求失败；`flush_resolution` 已经记下 `last_sent`，之后每帧的
	/// `want` 都被当成重复请求丢掉——桌面永远停在连接尺寸 1280×800，
	/// 工具栏挂着一条「disp 通道还没连上」的报错。
	#[test]
	fn display_ready_allows_follow_to_retry_after_early_failure() {
		let mut resolution = Resolution::new((1280, 800));
		resolution.follow = true;

		// 模拟 flush：先记 last_sent，再发，结果通道没就绪、失败
		resolution.want((1800, 1314));
		assert_eq!(resolution.pending.expect("应入队").0, (1800, 1314));
		resolution.pending = None;
		resolution.last_sent = Some((1800, 1314));

		// 不清 `last_sent`：这一帧和之后每一帧的请求都会被丢掉
		resolution.want((1800, 1314));
		assert!(resolution.pending.is_none(), "这正是那个 bug 的形态");

		// 收到 DisplayReady 后清掉 → 下一帧能重发
		resolution.last_sent = None;
		resolution.want((1800, 1314));
		assert_eq!(
			resolution.pending.expect("应重新入队").0,
			(1800, 1314),
			"通道就绪后要能重发首次请求"
		);
	}

	// ---- 组合键转发（含 macOS 的 Cmd → Ctrl 映射） ----

	/// **回归（2026-12-29）**：⌘S 必须能转发到远端（Cmd 映射为 Control）。
	///
	/// 真机反馈「ctrl+s 传不到远端去，ctrl+c 和 ctrl+v 都可以」：
	/// ⌘C/⌘V 走剪贴板专用路径所以能用，旧规则把「Cmd 按着」整类挡掉，
	/// ⌘S / ⌘A / ⌘Z 全丢。现在除剪贴板组合外一律转发。
	#[test]
	fn command_shortcuts_other_than_clipboard_are_forwarded() {
		let cmd = egui::Modifiers {
			command: true,
			mac_cmd: true,
			..Default::default()
		};
		assert!(
			should_forward_key(cmd, egui::Key::S, Some(egui::Key::S)),
			"Cmd+S 必须转发（映射成远端 Ctrl+S）"
		);
		assert!(
			should_forward_key(cmd, egui::Key::A, Some(egui::Key::A)),
			"Cmd+A 必须转发"
		);
		assert!(
			should_forward_key(cmd, egui::Key::Z, Some(egui::Key::Z)),
			"Cmd+Z 必须转发"
		);
		// Cmd 键本身也要转发（映射成 ControlLeft/Right 见 rdp_key_for_forwarding）
		assert!(
			should_forward_key(cmd, egui::Key::SuperLeft, Some(egui::Key::SuperLeft)),
			"Cmd 按下要转发，否则远端收不到 Ctrl 修饰"
		);
		// 剪贴板组合仍由专用路径处理，不在这里转发
		assert!(
			!should_forward_key(cmd, egui::Key::V, Some(egui::Key::V)),
			"Cmd+V 由粘贴路径处理"
		);
		assert!(
			!should_forward_key(cmd, egui::Key::C, Some(egui::Key::C)),
			"Cmd+C 由复制路径处理"
		);
		assert!(
			!should_forward_key(cmd, egui::Key::X, Some(egui::Key::X)),
			"Cmd+X 由剪切路径处理"
		);
	}

	/// Windows 的 Shift+Delete 不是剪贴板「剪切」，不能走注入 Ctrl+X 那条路。
	///
	/// 真机反馈：Windows 客户端上按 Shift+Delete，远端触发的是剪切/复制
	/// （剪贴板同步）而不是永久删除——根因是 egui-winit 把 Shift+Delete
	/// 转成了 `Event::Cut`。
	#[test]
	fn windows_shift_delete_is_not_a_clipboard_cut() {
		let shift = egui::Modifiers {
			shift: true,
			..Default::default()
		};
		assert!(
			is_shift_delete_cut(shift, true),
			"Windows 上 Shift+Delete 应识别为原始删除"
		);
		assert!(
			!is_shift_delete_cut(shift, false),
			"非 Windows 不做 Shift+Delete 识别"
		);
		let shift_alt = egui::Modifiers {
			shift: true,
			alt: true,
			..Default::default()
		};
		assert!(
			is_shift_delete_cut(shift_alt, true),
			"Shift+Alt+Delete 里的 Shift+Delete 同样是原始删除"
		);
		// Windows 上 Ctrl 同时置 ctrl 与 command
		let ctrl = egui::Modifiers {
			ctrl: true,
			command: true,
			..Default::default()
		};
		assert!(!is_shift_delete_cut(ctrl, true), "Ctrl+X 仍是剪切");
		let ctrl_shift = egui::Modifiers {
			shift: true,
			ctrl: true,
			command: true,
			..Default::default()
		};
		assert!(
			!is_shift_delete_cut(ctrl_shift, true),
			"Ctrl+Shift+X 仍是剪切"
		);
	}

	/// 非 command 修饰（ctrl / shift / alt）不影响转发——远端自己的
	/// 组合键（如终端 Ctrl+C）靠它；`Ctrl+Alt+Delete` 是例外，见下一个测试。
	#[test]
	fn ctrl_shift_alt_do_not_suppress_forwarding() {
		let ctrl = egui::Modifiers {
			ctrl: true,
			..Default::default()
		};
		assert!(should_forward_key(ctrl, egui::Key::S, Some(egui::Key::S)));
		let shift_alt = egui::Modifiers {
			shift: true,
			alt: true,
			..Default::default()
		};
		assert!(should_forward_key(
			shift_alt,
			egui::Key::S,
			Some(egui::Key::S)
		));
		// 无修饰键：正常转发
		assert!(should_forward_key(
			egui::Modifiers::default(),
			egui::Key::S,
			Some(egui::Key::S)
		));
	}

	/// Ctrl+Alt+Delete 只作用本机，不透传到远端（包括 macOS 的
	/// Cmd+Option+Delete：转发层会把 Cmd 映射成 Control）。
	/// 远端安全注意序列只能从「组合键」菜单显式发送。
	#[test]
	fn secure_attention_shortcut_is_not_forwarded() {
		let ctrl_alt = egui::Modifiers {
			ctrl: true,
			alt: true,
			..Default::default()
		};
		assert!(
			!should_forward_key(ctrl_alt, egui::Key::Delete, Some(egui::Key::Delete)),
			"Ctrl+Alt+Delete 不能转发给远端"
		);
		// Windows 上 ctrl 同时置 command，两种形态都要挡
		let ctrl_alt_command = egui::Modifiers {
			ctrl: true,
			command: true,
			alt: true,
			..Default::default()
		};
		assert!(
			!should_forward_key(ctrl_alt_command, egui::Key::Delete, Some(egui::Key::Delete)),
			"Windows 形态的 Ctrl+Alt+Delete 也不能转发"
		);
		let cmd_alt = egui::Modifiers {
			command: true,
			mac_cmd: true,
			alt: true,
			..Default::default()
		};
		assert!(
			!should_forward_key(cmd_alt, egui::Key::Delete, Some(egui::Key::Delete)),
			"macOS 的 Cmd+Option+Delete 同样不能转发"
		);
		// 只按 Ctrl+Delete / Alt+Delete 不是 SAS，仍照常转发
		let ctrl = egui::Modifiers {
			ctrl: true,
			..Default::default()
		};
		assert!(should_forward_key(
			ctrl,
			egui::Key::Delete,
			Some(egui::Key::Delete)
		));
		let alt = egui::Modifiers {
			alt: true,
			..Default::default()
		};
		assert!(should_forward_key(
			alt,
			egui::Key::Delete,
			Some(egui::Key::Delete)
		));
	}

	// ---- 缩放几何 ----

	/// **回归（第二十六轮）**：Ctrl+V 只走「同步 + 注入」，不再转发裸 V。
	///
	/// 用户从 Windows 过来，习惯按 Ctrl+V。egui 在 macOS 上同样把它
	/// 认成粘贴（兜底逻辑按 `command || ctrl` 判），于是同一个动作走了
	/// 两条路：兜底注入的 Ctrl+V 一次、裸键转发的 V 再一次 → **粘两遍**。
	/// 这里只掐掉 V，Ctrl+C / Ctrl+X 必须照常转发（远端终端里
	/// Ctrl+C 是中断，不能吞）。
	#[test]
	fn ctrl_v_is_not_forwarded_but_ctrl_c_is() {
		let ctrl = egui::Modifiers {
			ctrl: true,
			..Default::default()
		};
		assert!(
			!should_forward_key(ctrl, egui::Key::V, Some(egui::Key::V)),
			"Ctrl+V 由我们自己注入，再转发裸 V 会粘两次"
		);
		assert!(
			should_forward_key(ctrl, egui::Key::C, Some(egui::Key::C)),
			"Ctrl+C 必须照常转发——远端终端靠它中断"
		);
		assert!(
			should_forward_key(ctrl, egui::Key::X, Some(egui::Key::X)),
			"Ctrl+X 也必须照常转发"
		);
		// 没有修饰键时 V 正常转发
		assert!(
			should_forward_key(egui::Modifiers::default(), egui::Key::V, Some(egui::Key::V)),
			"裸 V 必须转发"
		);
	}

	/// 用户的两种习惯：Windows 下 Ctrl+V，mac 下 Cmd+V（外接键盘的 win 键）。
	/// 两条都必须被认成粘贴，否则其中一种会退化成「远端收到字面的 v」。
	#[test]
	fn both_ctrl_v_and_cmd_v_are_paste_shortcuts() {
		let cmd = egui::Modifiers {
			command: true,
			mac_cmd: true,
			..Default::default()
		};
		let ctrl = egui::Modifiers {
			ctrl: true,
			..Default::default()
		};
		assert!(
			is_paste_shortcut(cmd, egui::Key::V, Some(egui::Key::V)),
			"Cmd+V（mac 习惯）必须认"
		);
		assert!(
			is_paste_shortcut(ctrl, egui::Key::V, Some(egui::Key::V)),
			"Ctrl+V（Windows 习惯）必须认"
		);
		// 非拉丁布局：逻辑键不是 V，但物理位置是 V
		assert!(
			is_paste_shortcut(ctrl, egui::Key::Y, Some(egui::Key::V)),
			"按位置认键——逻辑键不是 V 时也要能粘"
		);
		// 别误伤：单按 V、Cmd+C、Ctrl+X 都不是粘贴
		assert!(!is_paste_shortcut(
			egui::Modifiers::default(),
			egui::Key::V,
			Some(egui::Key::V)
		));
		assert!(!is_paste_shortcut(cmd, egui::Key::C, Some(egui::Key::C)));
		assert!(!is_paste_shortcut(ctrl, egui::Key::X, Some(egui::Key::X)));
	}

	/// 1024×768 的远端桌面放进 800×600 的可用区域。
	const FRAME: egui::Vec2 = egui::vec2(1024.0, 768.0);
	const AVAIL: egui::Vec2 = egui::vec2(800.0, 600.0);

	#[test]
	fn fit_keeps_the_whole_desktop_visible() {
		let geometry = scale_geometry(ScaleMode::Fit, 1.0, 1.0, FRAME, AVAIL, 1.0);
		// 限制来自宽度：800/1024 比 600/768 小
		assert_eq!(geometry.size.x, 800.0);
		assert_eq!(geometry.size.y, 600.0);
		assert_eq!(geometry.overflow, Overflow::Fits);
	}

	/// 铺满必须**不留黑边**：取两个方向里较大的缩放比。
	///
	/// 可用区特意用长宽比不同的 900×400——若宽高比恰好与画面相同
	/// （比如 800×600 对 1024×768），两种模式会算出同一个比例，测不出差别。
	#[test]
	fn fill_covers_every_edge() {
		let wide = egui::vec2(900.0, 400.0);
		let geometry = scale_geometry(ScaleMode::Fill, 1.0, 1.0, FRAME, wide, 1.0);
		// 宽度受限：900/1024 比 400/768 大，取它 → 宽度正好铺满
		assert_eq!(geometry.size.x, 900.0);
		// 高度按宽度等比放大到 675，超出可用高度 → 由面板裁掉上下
		assert!(
			geometry.size.y > wide.y,
			"铺满时高度应超出可用区域，实际 {} vs {}",
			geometry.size.y,
			wide.y
		);
		assert_eq!(geometry.overflow, Overflow::Crop);
	}

	/// 原始大小 = 远端 1 像素对屏幕 1 像素，所以要除以倍率。
	#[test]
	fn actual_is_one_to_one_device_pixels() {
		let retina = scale_geometry(ScaleMode::Actual, 1.0, 1.0, FRAME, AVAIL, 2.0);
		assert_eq!(retina.size.x, 512.0);
		assert_eq!(retina.size.y, 384.0);

		// 普通屏上就是原始像素
		let normal = scale_geometry(ScaleMode::Actual, 1.0, 1.0, FRAME, AVAIL, 1.0);
		assert_eq!(normal.size.x, 1024.0);
	}

	#[test]
	fn custom_factor_scales_relative_to_device_pixels() {
		let geometry = scale_geometry(ScaleMode::Custom, 0.5, 1.0, FRAME, AVAIL, 2.0);
		// 0.5 倍 ÷ 2 倍率 = 画面按 1/4 原始像素显示
		assert_eq!(geometry.size.x, 256.0);
		assert_eq!(geometry.overflow, Overflow::Fits);
	}

	/// 内容放大倍数要把本机显示尺寸一起放大：1920×1080 + 500% 在
	/// 自定义（100%）下直接按 5 倍绘制（远端仍是 1920×1080），不是固定大小。
	#[test]
	fn content_zoom_magnifies_actual_and_custom_locally() {
		// 1920×1080 + 500%，Retina 2x：scale = 1 × 5 ÷ 2 → 4800×2700 逻辑点
		let custom = scale_geometry(
			ScaleMode::Custom,
			1.0,
			5.0,
			egui::vec2(1920.0, 1080.0),
			AVAIL,
			2.0,
		);
		assert_eq!(custom.size.x, 4800.0);
		assert_eq!(custom.size.y, 2700.0);
		assert_eq!(custom.overflow, Overflow::Scroll);

		// 原始大小同样跟着放大：200% 时远端 1 像素占 2 个设备像素
		let retina = scale_geometry(ScaleMode::Actual, 1.0, 2.0, FRAME, AVAIL, 2.0);
		assert_eq!(retina.size.x, 1024.0);

		// 适应窗口已通过「请求缩小 + 填满」兑现倍数，不能再乘一次
		let fit = scale_geometry(ScaleMode::Fit, 1.0, 4.0, FRAME, AVAIL, 1.0);
		assert_eq!(fit.size.x, 800.0);
	}

	/// 自定义放大到超出窗口时给滚动条，而不是把画面裁掉——原始大小同理。
	#[test]
	fn overscrolled_actual_and_custom_scroll() {
		let big = scale_geometry(ScaleMode::Actual, 1.0, 1.0, FRAME, AVAIL, 0.5);
		assert_eq!(big.overflow, Overflow::Scroll);
		let big_custom = scale_geometry(ScaleMode::Custom, 4.0, 1.0, FRAME, AVAIL, 1.0);
		assert_eq!(big_custom.overflow, Overflow::Scroll);
	}

	/// 铺满画大了是**故意**的，不该给滚动条；适应窗口永远不滚动。
	#[test]
	fn fit_never_scrolls_and_fill_never_scrolls() {
		let tiny = egui::vec2(100.0, 80.0);
		assert_eq!(
			scale_geometry(ScaleMode::Fit, 1.0, 1.0, FRAME, tiny, 1.0).overflow,
			Overflow::Fits
		);
		assert_eq!(
			scale_geometry(ScaleMode::Fill, 1.0, 1.0, FRAME, tiny, 1.0).overflow,
			Overflow::Crop
		);
	}

	/// 两种基准在普通屏上应当一致——否则「原始大小」和「适应窗口」的差别
	/// 会在 Retina 与普通屏之间表现得不一致。
	#[test]
	fn custom_at_100_percent_equals_actual_on_normal_display() {
		let actual = scale_geometry(ScaleMode::Actual, 1.0, 1.0, FRAME, AVAIL, 1.0);
		let custom = scale_geometry(ScaleMode::Custom, 1.0, 1.0, FRAME, AVAIL, 1.0);
		assert_eq!(actual.size, custom.size);
		assert_eq!(actual.overflow, custom.overflow);
	}

	/// 退化输入要有定义：0 尺寸不能产生 inf / NaN（会画出一块看不见的东西）。
	#[test]
	fn degenerate_inputs_are_handled() {
		let zero_frame = scale_geometry(ScaleMode::Fit, 1.0, 1.0, egui::Vec2::ZERO, AVAIL, 1.0);
		assert_eq!(zero_frame.size, egui::Vec2::ZERO);
		assert_eq!(zero_frame.overflow, Overflow::Fits);

		let zero_avail = scale_geometry(ScaleMode::Fit, 1.0, 1.0, FRAME, egui::Vec2::ZERO, 1.0);
		assert_eq!(zero_avail.overflow, Overflow::Fits);

		// 倍率为 0 不能把尺寸算成无穷大
		let zero_ppp = scale_geometry(ScaleMode::Actual, 1.0, 1.0, FRAME, AVAIL, 0.0);
		assert_eq!(zero_ppp.size, FRAME);
	}

	/// 缩放变了，`desktop_pos` 照样按新的 image_rect 反算——这是四档共用的
	/// 那条路径，测它保证换档不会把坐标映射弄歪。
	#[test]
	fn desktop_pos_follows_the_scaled_rect() {
		let desktop = [1024, 768];
		// 适应窗口：画面 800×600 摆在 (0,0)-(800,600) 的区域正中
		let rect = egui::Rect::from_min_max(egui::pos2(100.0, 100.0), egui::pos2(900.0, 700.0));
		assert_eq!(
			desktop_pos(rect, desktop, egui::pos2(500.0, 400.0)),
			Some((512, 384))
		);
		// 原始大小下画面更小，rect 也更小，但中心点仍映射到桌面中心
		let small = egui::Rect::from_min_max(egui::pos2(300.0, 200.0), egui::pos2(812.0, 584.0));
		assert_eq!(
			desktop_pos(small, desktop, egui::pos2(556.0, 392.0)),
			Some((512, 384))
		);
	}

	// ---- 光标定位 ----

	/// 指针在画面内才画远端光标；移出去就交给本机光标。
	#[test]
	fn pointer_over_desktop_tracks_leaving_the_frame() {
		let image = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1024.0, 768.0));
		assert!(
			pointer_over_desktop(image, Some(egui::pos2(500.0, 400.0))),
			"画面正中应算在画面上"
		);
		assert!(
			!pointer_over_desktop(image, Some(egui::pos2(1100.0, 400.0))),
			"移到画面右侧之外应交还本机光标"
		);
		assert!(
			!pointer_over_desktop(image, Some(egui::pos2(500.0, -10.0))),
			"移到画面上方之外（标签栏）应交还本机光标"
		);
		assert!(
			!pointer_over_desktop(image, None),
			"指针不在窗口上（切到别的应用）时不该画远端光标"
		);
	}

	/// 铺满缩放下画面被面板裁掉一部分——裁掉的区域外仍要算移出。
	#[test]
	fn pointer_over_desktop_uses_the_image_rect_not_the_panel() {
		// 画面比可视区大，四周一圈被裁掉；画面外那圈不该画远端光标
		let image = egui::Rect::from_min_max(egui::pos2(-40.0, -30.0), egui::pos2(1080.0, 810.0));
		assert!(pointer_over_desktop(image, Some(egui::pos2(-20.0, -20.0))));
		assert!(!pointer_over_desktop(image, Some(egui::pos2(-60.0, 400.0))));
		assert!(!pointer_over_desktop(image, Some(egui::pos2(500.0, 820.0))));
	}

	/// 一帧内攒了多条系统原始鼠标事件时，中间轨迹必须逐条保留，不能被
	/// 「只取 pointer_latest_pos()」合并成一条——两级嵌套下每合并一次就多
	/// 一帧延迟。相邻重复坐标与画布外的事件仍要滤掉。
	#[test]
	fn pointer_move_coords_keeps_intermediate_positions_in_one_frame() {
		let image = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1024.0, 768.0));
		let clip = egui::Rect::from_min_max(egui::pos2(100.0, 0.0), egui::pos2(900.0, 768.0));
		let events = vec![
			egui::Event::PointerMoved(egui::pos2(50.0, 100.0)), // 滚动条区，不在 clip 内
			egui::Event::PointerMoved(egui::pos2(200.0, 100.0)),
			egui::Event::PointerMoved(egui::pos2(200.4, 100.0)), // 同一桌面像素，去重
			egui::Event::PointerMoved(egui::pos2(400.0, 100.0)),
			egui::Event::PointerMoved(egui::pos2(200.0, 100.0)), // 帧内折返，保留
			egui::Event::PointerMoved(egui::pos2(1200.0, 100.0)), // 画面外
		];
		assert_eq!(
			pointer_move_coords(&events, image, [1024, 768], Some(clip), Some((10, 10))),
			vec![(200, 100), (400, 100), (200, 100)]
		);
		// 上一条已经是 (200,100) 时不重复发首条
		assert_eq!(
			pointer_move_coords(&events, image, [1024, 768], Some(clip), Some((200, 100))),
			vec![(400, 100), (200, 100)]
		);
	}

	// ---- 键鼠事件 ----

	/// 居中且带留白的画面：400×300 点画 1600×1200 的桌面。
	fn sample_rect() -> egui::Rect {
		egui::Rect::from_min_max(egui::pos2(100.0, 100.0), egui::pos2(500.0, 400.0))
	}

	#[test]
	fn desktop_pos_maps_corners() {
		let rect = sample_rect();
		let size = [1600, 1200];
		assert_eq!(
			desktop_pos(rect, size, egui::pos2(100.0, 100.0)),
			Some((0, 0))
		);
		// 右下角落在地一个像素之外，夹回最后一列 / 最后一行
		assert_eq!(
			desktop_pos(rect, size, egui::pos2(500.0, 400.0)),
			Some((1599, 1199))
		);
	}

	#[test]
	fn desktop_pos_maps_center() {
		let rect = sample_rect();
		assert_eq!(
			desktop_pos(rect, [1600, 1200], egui::pos2(300.0, 250.0)),
			Some((800, 600))
		);
	}

	/// 缩放比不能靠"可用区域"算——画面居中，左侧有留白，
	/// 用错基准会让整块坐标平移。
	#[test]
	fn desktop_pos_respects_letterbox_offset() {
		let rect = sample_rect();
		// 画面左沿再往左 100 点是留白，应夹到 0 而不是负数
		assert_eq!(
			desktop_pos(rect, [1600, 1200], egui::pos2(0.0, 250.0)),
			Some((0, 600))
		);
	}

	#[test]
	fn desktop_pos_clamps_outside() {
		let rect = sample_rect();
		let size = [1600, 1200];
		// 右下方向拖出画面：夹到右下角，输入不中断
		assert_eq!(
			desktop_pos(rect, size, egui::pos2(9999.0, 9999.0)),
			Some((1599, 1199))
		);
		assert_eq!(
			desktop_pos(rect, size, egui::pos2(-9999.0, -9999.0)),
			Some((0, 0))
		);
	}

	#[test]
	fn desktop_pos_rejects_degenerate_geometry() {
		let rect = sample_rect();
		assert_eq!(desktop_pos(rect, [0, 1200], egui::pos2(300.0, 250.0)), None);
		assert_eq!(desktop_pos(rect, [1600, 0], egui::pos2(300.0, 250.0)), None);
		let empty = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(0.0, 0.0));
		assert_eq!(desktop_pos(empty, [1600, 1200], egui::pos2(0.0, 0.0)), None);
	}

	/// 窗口比桌面像素还大时（放大显示），坐标同样要对。
	#[test]
	fn desktop_pos_handles_upscaled_display() {
		// 100×100 点画 50×50 的桌面 → 放大 2 倍
		let rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 100.0));
		assert_eq!(
			desktop_pos(rect, [50, 50], egui::pos2(50.0, 50.0)),
			Some((25, 25))
		);
	}

	#[test]
	fn wheel_line_unit_counts_as_notches() {
		let delta = egui::vec2(0.0, 2.0);
		assert_eq!(
			wheel_delta_in_notches(egui::MouseWheelUnit::Line, delta),
			egui::vec2(0.0, 2.0)
		);
	}

	#[test]
	fn wheel_point_unit_scales_by_step() {
		let delta = egui::vec2(0.0, POINTS_PER_WHEEL_NOTCH * 2.0);
		assert_eq!(
			wheel_delta_in_notches(egui::MouseWheelUnit::Point, delta),
			egui::vec2(0.0, 2.0)
		);
	}

	#[test]
	fn wheel_page_unit_is_multiplied() {
		let delta = egui::vec2(0.0, 1.0);
		assert_eq!(
			wheel_delta_in_notches(egui::MouseWheelUnit::Page, delta),
			egui::vec2(0.0, NOTCHES_PER_WHEEL_PAGE)
		);
	}

	#[test]
	fn drain_notches_keeps_remainder_with_sign() {
		let (whole, rest) = drain_notches(egui::vec2(2.7, -0.5));
		assert_eq!(whole, (2, 0));
		// 向上的欠账与向下的欠账都不能被抹平
		assert!((rest.x - 0.7).abs() < 1e-6);
		assert!((rest.y + 0.5).abs() < 1e-6);
	}

	/// 慢速滚动：每次不足一格，攒够才发一条——不能一路舍成 0。
	#[test]
	fn drain_notches_accumulates_small_steps() {
		let step = egui::vec2(0.0, 0.4);
		let mut accum = egui::Vec2::ZERO;
		let mut emitted = 0;
		for _ in 0..3 {
			accum += step;
			let (whole, rest) = drain_notches(accum);
			emitted += whole.1;
			accum = rest;
		}
		assert_eq!(emitted, 1, "三次 0.4 格应攒出一条");
		assert!((accum.y - 0.2).abs() < 1e-6, "余量应当留下");
	}

	#[test]
	fn drain_notches_passes_whole_values_through() {
		let (whole, rest) = drain_notches(egui::vec2(-3.0, 1.0));
		assert_eq!(whole, (-3, 1));
		assert_eq!(rest, egui::Vec2::ZERO);
	}

	#[test]
	fn maps_letters_digits_and_navigation() {
		assert_eq!(rdp_key(egui::Key::A), Some(RdpKey::A));
		assert_eq!(rdp_key(egui::Key::Num0), Some(RdpKey::Digit0));
		assert_eq!(rdp_key(egui::Key::Tab), Some(RdpKey::Tab));
		assert_eq!(rdp_key(egui::Key::ArrowLeft), Some(RdpKey::ArrowLeft));
	}

	/// 修饰键必须按左右分开——远端 Ctrl+Alt+Del 之类靠它区分。
	#[test]
	fn maps_both_sides_of_modifiers() {
		assert_eq!(rdp_key(egui::Key::ShiftLeft), Some(RdpKey::ShiftLeft));
		assert_eq!(rdp_key(egui::Key::ShiftRight), Some(RdpKey::ShiftRight));
		assert_eq!(rdp_key(egui::Key::ControlLeft), Some(RdpKey::ControlLeft));
		assert_eq!(rdp_key(egui::Key::ControlRight), Some(RdpKey::ControlRight));
		assert_eq!(rdp_key(egui::Key::AltRight), Some(RdpKey::AltRight));
		// macOS 上 Cmd 映射成 Control：⌘S 到远端才是 Ctrl+S（见函数文档）。
		// 非 macOS 保持 Super（Win 键）不变。
		#[cfg(target_os = "macos")]
		{
			assert_eq!(
				rdp_key_for_forwarding(egui::Key::SuperLeft),
				Some(RdpKey::ControlLeft)
			);
			assert_eq!(
				rdp_key_for_forwarding(egui::Key::SuperRight),
				Some(RdpKey::ControlRight)
			);
		}
		#[cfg(not(target_os = "macos"))]
		{
			assert_eq!(
				rdp_key_for_forwarding(egui::Key::SuperLeft),
				Some(RdpKey::SuperLeft)
			);
		}
		assert_eq!(
			rdp_key_for_forwarding(egui::Key::S),
			Some(RdpKey::S),
			"普通字母不受映射影响"
		);
	}

	/// 退回逻辑键时要认得 Shift 派生字符，否则 `?` `:` `|` 这些会丢。
	#[test]
	fn maps_shift_derived_characters_to_physical_keys() {
		assert_eq!(rdp_key(egui::Key::Questionmark), Some(RdpKey::Slash));
		assert_eq!(rdp_key(egui::Key::Colon), Some(RdpKey::Semicolon));
		assert_eq!(rdp_key(egui::Key::Pipe), Some(RdpKey::Backslash));
		assert_eq!(rdp_key(egui::Key::Plus), Some(RdpKey::Equals));
	}

	/// 派生事件不转发：真按键会另发一条，转发它就变成发两次。
	#[test]
	fn skips_derived_events() {
		assert_eq!(rdp_key(egui::Key::Copy), None);
		assert_eq!(rdp_key(egui::Key::Cut), None);
		assert_eq!(rdp_key(egui::Key::Paste), None);
	}

	#[test]
	fn maps_primary_buttons_only() {
		assert_eq!(
			rdp_button(egui::PointerButton::Primary),
			Some(RdpPointerButton::Left)
		);
		assert_eq!(
			rdp_button(egui::PointerButton::Secondary),
			Some(RdpPointerButton::Right)
		);
		assert_eq!(
			rdp_button(egui::PointerButton::Middle),
			Some(RdpPointerButton::Middle)
		);
		assert_eq!(rdp_button(egui::PointerButton::Extra1), None);
	}

	/// 三个按键各占一个槽——槽位撞车会让一个键的抬起清掉另一个键的状态。
	#[test]
	fn button_slots_are_distinct() {
		let slots = [
			button_slot(RdpPointerButton::Left),
			button_slot(RdpPointerButton::Middle),
			button_slot(RdpPointerButton::Right),
		];
		assert_eq!(
			slots.iter().collect::<std::collections::HashSet<_>>().len(),
			3
		);
		for slot in slots {
			assert!(slot < BUTTON_SLOTS);
		}
	}

	/// 断开后必须先问一句，确认之后画面才清空；重连从原参数重起，不自动倒计时。
	///
	/// 用 `127.0.0.1:1` 当目标：这个端口必然拒绝连接，会话线程会立刻回报
	/// `Ended`，正好走完整条「断开 → 告知 → 确认 → 重连」的路径。
	#[test]
	fn disconnect_asks_first_then_reconnects_on_demand() {
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"测试".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);

		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
		while !matches!(view.state, ViewState::Ended { .. }) && std::time::Instant::now() < deadline
		{
			view.poll(&ctx);
			std::thread::sleep(std::time::Duration::from_millis(20));
		}

		let ViewState::Ended { acknowledged, .. } = &view.state else {
			panic!("连不上的会话应进入 Ended，实际还没到");
		};
		assert!(
			!acknowledged,
			"断开后应先弹告知框——画面直接变空白等于什么都没说"
		);

		// 点「确定」
		view.acknowledge_end("测试断开".to_string(), false);
		assert!(view.texture.is_none(), "确认之后画面必须清空");
		assert!(
			matches!(
				view.state,
				ViewState::Ended {
					acknowledged: true,
					..
				}
			),
			"确认之后应停在「空白页 + 重新连接」"
		);

		// 点「重新连接」
		view.reconnect();
		assert!(
			matches!(view.state, ViewState::Connecting),
			"重连应回到连接中，而不是停在断开页"
		);
		assert!(view.texture.is_none(), "重连后不得残留上一条会话的画面");
	}

	/// 断开后那张冻结的画面**不能**继续画远端光标。
	///
	/// 真机现象：RDP 主动断开后，鼠标僵在黑屏左下角（断开那一刻的位置）动不了，
	/// 只有把指针移出整个窗口才恢复。原因是冻结画面仍走 `draw_cursor`：
	/// 远端光标被画成一个不会移动的假指针，本机光标又被 `CursorIcon::None` 藏了。
	#[test]
	fn frozen_frame_keeps_the_local_cursor_visible() {
		let ctx = egui::Context::default();
		ctx.run_ui(egui::RawInput::default(), |_ui| {})
			.textures_delta
			.clear();

		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"冻结".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);

		// 伪造断开前的那一刻：有画面、有远端光标、指针停在画面里
		let image = egui::ColorImage::example();
		view.texture = Some(ctx.load_texture(
			"daisy-test-frame",
			image.clone(),
			egui::TextureOptions::NEAREST,
		));
		view.cursor_image = Some(test_cursor_image());
		view.last_pointer = Some((8, 8));
		view.state = ViewState::Ended {
			reason: "测试断开".to_string(),
			acknowledged: false,
			// 这条用例测的是「断开后不能再画远端光标」，前提是曾经有画面
			ever_live: true,
		};

		let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
		let mut input = egui::RawInput {
			screen_rect: Some(screen),
			..Default::default()
		};
		input
			.events
			.push(egui::Event::PointerMoved(screen.center()));

		let mut output = ctx.run_ui(input, |ui| {
			view.paint_frame(ui, false);
		});
		output.textures_delta.clear();

		assert_ne!(
			output.platform_output.cursor_icon,
			egui::CursorIcon::None,
			"冻结的画面不该藏起本机光标，否则用户会觉得鼠标卡住不动"
		);
		assert!(
			output.platform_output.cursor_image.is_none(),
			"冻结的画面不该再套上远端系统光标"
		);
	}

	fn test_cursor_image() -> egui::CustomCursorImage {
		egui::CustomCursorImage {
			rgba: std::sync::Arc::from(vec![255u8; 16 * 16 * 4]),
			size: [16, 16],
			hotspot: [0, 0],
		}
	}

	/// 测试用的假弹层：更高图层（Middle）里一块 100×100 的悬停区，
	/// 正压在画面中心 (400,300) 上——模拟打开的分辨率下拉。
	fn popup(ctx: &egui::Context) {
		egui::Area::new(egui::Id::new("popup-under-test"))
			.fixed_pos(egui::pos2(350.0, 250.0))
			.show(ctx, |area| {
				area.allocate_exact_size(egui::vec2(100.0, 100.0), egui::Sense::hover());
				area.painter()
					.rect_filled(area.max_rect(), 0.0, egui::Color32::BLUE);
			});
	}

	/// 弹层浮在画面上时要把光标交还本机。
	///
	/// 分辨率下拉这类弹层画在画布上方的独立图层里：远端光标贴着指针画，
	/// 却被压在弹层底下；本机光标又按「指针在画面上」被藏起——
	/// 两头都看不见，用户看到的就是「菜单里没有指针」。
	#[test]
	fn floating_popup_layer_hands_the_cursor_back() {
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"弹层".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);

		// 有画面、有远端光标、指针停在画面正中
		let image = egui::ColorImage::new([64, 64], vec![egui::Color32::RED; 64 * 64]);
		view.texture = Some(ctx.load_texture(
			"daisy-test-frame",
			image.clone(),
			egui::TextureOptions::NEAREST,
		));
		view.cursor_image = Some(test_cursor_image());
		view.frame_size = [64, 64];
		view.last_pointer = Some((32, 32));

		let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
		let pointer = screen.center();
		let mut input = egui::RawInput {
			screen_rect: Some(screen),
			..Default::default()
		};
		input.events.push(egui::Event::PointerMoved(pointer));

		// 第一帧只负责把弹层的 Area 状态登记进 memory（`layer_id_at` 要到
		// 第二帧才查得到）；真实场景里用户把鼠标移到弹层上时早已是第二帧。
		// 被丢弃的帧要清掉纹理增量，否则 epaint 的 drop 守卫会报错。
		let mut first = ctx.run_ui(input.clone(), |ui| {
			popup(ui.ctx());
			view.paint_frame(ui, true);
		});
		first.textures_delta.clear();

		let mut output = ctx.run_ui(input, |ui| {
			popup(ui.ctx());
			view.paint_frame(ui, true);
		});
		output.textures_delta.clear();

		assert_ne!(
			output.platform_output.cursor_icon,
			egui::CursorIcon::None,
			"指针在弹层上时本机光标必须可见"
		);
		assert!(
			output.platform_output.cursor_image.is_none(),
			"指针在弹层上时必须交还本机光标，不能继续套着远端位图"
		);
	}

	/// 同样的布局，指针在弹层**外**的画面上时远端光标照常接管。
	///
	/// 守住「弹层让路」不变成「永远让路」：`layer_id_at` 只查登记过的
	/// Area 层，指针在画布上时返回 `None`，不能误判成「有东西挡着」。
	#[test]
	fn the_canvas_layer_still_takes_over_the_cursor() {
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"画布".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);

		let image = egui::ColorImage::new([64, 64], vec![egui::Color32::RED; 64 * 64]);
		view.texture = Some(ctx.load_texture(
			"daisy-test-frame",
			image.clone(),
			egui::TextureOptions::NEAREST,
		));
		view.cursor_image = Some(test_cursor_image());
		view.frame_size = [64, 64];
		view.last_pointer = Some((32, 32));

		let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
		// 指针在画面正中；弹层摆在角落，不碰指针
		let mut input = egui::RawInput {
			screen_rect: Some(screen),
			..Default::default()
		};
		input
			.events
			.push(egui::Event::PointerMoved(screen.center()));

		let mut output = ctx.run_ui(input, |ui| {
			egui::Area::new(egui::Id::new("popup-under-test"))
				.fixed_pos(egui::pos2(10.0, 10.0))
				.show(ui.ctx(), |area| {
					area.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::hover());
					area.painter()
						.rect_filled(area.max_rect(), 0.0, egui::Color32::BLUE);
				});
			view.paint_frame(ui, true);
		});
		output.textures_delta.clear();

		assert!(
			output.platform_output.cursor_image.is_some(),
			"指针在画面上（弹层之外）时应装上远端系统光标"
		);
	}

	/// 服务端要求隐藏光标（`SYSPTR_NULL`）时不画旧位图，且本机光标仍保持隐藏。
	#[test]
	fn server_hidden_cursor_is_not_painted_and_keeps_local_cursor_hidden() {
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"隐藏光标".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);

		let image = egui::ColorImage::new([64, 64], vec![egui::Color32::RED; 64 * 64]);
		view.texture = Some(ctx.load_texture(
			"daisy-test-frame",
			image.clone(),
			egui::TextureOptions::NEAREST,
		));
		view.frame_size = [64, 64];
		view.last_pointer = Some((32, 32));
		let sprite = daisy_rdp::CursorSprite {
			width: 16,
			height: 16,
			hot_x: 0,
			hot_y: 0,
			pixels: vec![255; 16 * 16 * 4],
		};
		view.upload_cursor(1, Some(&sprite));
		assert!(!view.cursor_hidden && view.cursor_sprite.is_some());

		// 服务端要求隐藏：旧位图必须丢掉，不能继续展示过期形状
		view.upload_cursor(2, None);
		assert!(view.cursor_hidden);
		assert!(view.cursor_sprite.is_none());
		assert!(view.cursor_image.is_none());

		let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
		let mut input = egui::RawInput {
			screen_rect: Some(screen),
			focused: true,
			..Default::default()
		};
		input
			.events
			.push(egui::Event::PointerMoved(screen.center()));
		let mut output = ctx.run_ui(input, |ui| {
			view.paint_frame(ui, true);
		});
		output.textures_delta.clear();
		assert_eq!(
			output.platform_output.cursor_icon,
			egui::CursorIcon::None,
			"服务端要求隐藏时本机箭头也不能露出来"
		);
		assert!(
			output.platform_output.cursor_image.is_none(),
			"服务端要求隐藏时不能继续套着远端光标位图"
		);

		// 服务端恢复显示：隐藏解除、位图重建
		view.upload_cursor(3, Some(&sprite));
		assert!(!view.cursor_hidden);
		view.refresh_cursor_image(
			egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(64.0, 64.0)),
			1.0,
		);
		assert!(view.cursor_image.is_some());
	}

	/// 注册成系统光标时，RGBA 必须是直通的、尺寸与热点要合法。
	/// winit 对热点越界会直接拒绝整张光标，所以服务端给越界热点时必须夹住。
	#[test]
	fn uploaded_cursor_image_has_valid_hotspot_and_rgba() {
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"系统光标".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);
		let sprite = daisy_rdp::CursorSprite {
			width: 16,
			height: 12,
			hot_x: 40,
			hot_y: 30,
			pixels: (0..16 * 12 * 4).map(|i| (i % 256) as u8).collect(),
		};
		view.upload_cursor(1, Some(&sprite));
		view.frame_size = [16, 12];
		view.refresh_cursor_image(
			egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(16.0, 12.0)),
			1.0,
		);
		let image = view.cursor_image.expect("应注册系统光标位图");
		assert_eq!(image.size, [16, 12]);
		assert_eq!(image.hotspot, [15, 11], "越界热点应夹到尺寸内");
		assert_eq!(image.rgba.as_ref(), sprite.pixels.as_slice());
	}

	/// 自动 DPI（远端 200%、Retina ppp=2）下光标位图按显示比例缩放：
	/// macOS 的 winit 按逻辑点摆位 → 0.5（32→16）；Windows 的 winit 按物理
	/// 像素建位图 → 再乘 ppp → 1.0（32→32），否则 Windows 上会只有一半大。
	/// 同一序号与比例下应复用缓存。
	#[test]
	fn cursor_image_is_scaled_to_displayed_frame_size() {
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"自动 DPI 光标".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			2.0,
		);
		// 远端 2560×1600（200% DPI）铺进 1280×800 逻辑点（ppp=2.0）
		view.frame_size = [2560, 1600];
		let sprite = daisy_rdp::CursorSprite {
			width: 32,
			height: 32,
			hot_x: 10,
			hot_y: 6,
			pixels: vec![255; 32 * 32 * 4],
		};
		view.upload_cursor(1, Some(&sprite));
		let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 800.0));
		view.refresh_cursor_image(rect, 2.0);
		let image = view.cursor_image.clone().expect("应生成缩放后的系统光标");
		let expected: u16 = if cfg!(target_os = "windows") { 32 } else { 16 };
		assert_eq!(
			image.size,
			[expected, expected],
			"windows 按物理像素（32→32），其余按逻辑点（32→16）"
		);
		let expected_hot = [10 * expected / 32, 6 * expected / 32];
		assert_eq!(image.hotspot, expected_hot, "热点应随比例缩放");
		assert_eq!(
			image.rgba.len(),
			usize::from(expected) * usize::from(expected) * 4
		);
		assert!(image.rgba.iter().all(|&byte| byte == 255));

		// 同一光标、同一比例：复用同一份 Arc，不重采样也不重复上传系统光标
		view.refresh_cursor_image(rect, 2.0);
		assert!(std::sync::Arc::ptr_eq(
			&image.rgba,
			&view.cursor_image.as_ref().expect("光标仍在").rgba
		));

		// 窗口/缩放变化后必须按新比例重建
		view.refresh_cursor_image(
			egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(640.0, 400.0)),
			2.0,
		);
		assert_eq!(
			view.cursor_image.expect("应重建光标").size,
			[expected / 2, expected / 2]
		);
	}

	/// Windows 的 winit 按**物理像素**建光标位图（`CreateIconIndirect`），
	/// macOS 按逻辑点摆位（`NSImage::initWithSize`）——同一个 `pixels_per_point`
	/// 下两种语义的换算差异必须在。
	#[test]
	fn cursor_scale_distinguishes_physical_and_logical_platforms() {
		// Windows 语义（physical=true）：自动 DPI，远端 1:1 物理像素 → 1.0（不能砍半）
		assert_eq!(
			cursor_scale(1280.0, 800.0, [2560, 1600], 2.0, true),
			[1.0, 1.0]
		);
		// Windows 语义：普通模式（远端 1280 铺满 1280 逻辑点 = 2560 物理像素）→ 2.0
		assert_eq!(
			cursor_scale(1280.0, 800.0, [1280, 800], 2.0, true),
			[2.0, 2.0]
		);
		// macOS 语义（physical=false）：逻辑点
		assert_eq!(
			cursor_scale(1280.0, 800.0, [2560, 1600], 2.0, false),
			[0.5, 0.5]
		);
		// ppp 非法按 1.0 兜底
		assert_eq!(
			cursor_scale(1280.0, 800.0, [2560, 1600], f32::NAN, true),
			[0.5, 0.5]
		);
	}

	/// 指针在画面上时安装系统自定义光标；移出画面后必须清掉。
	///
	/// `PlatformOutput::cursor_image` 是 sticky 的，少了主动清理，
	/// 远端光标会一直贴在工具栏/侧边栏上不跟手。
	#[test]
	fn native_cursor_is_installed_over_the_canvas_and_cleared_when_leaving() {
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"系统光标".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);
		let image = egui::ColorImage::new([64, 64], vec![egui::Color32::RED; 64 * 64]);
		view.texture =
			Some(ctx.load_texture("daisy-test-frame", image, egui::TextureOptions::NEAREST));
		view.cursor_image = Some(test_cursor_image());
		view.frame_size = [64, 64];

		let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
		let over = egui::RawInput {
			screen_rect: Some(screen),
			focused: true,
			events: vec![egui::Event::PointerMoved(screen.center())],
			..Default::default()
		};
		// 第一帧建立布局，第二帧才判定 hovered
		let mut first = ctx.run_ui(over.clone(), |ui| view.paint_frame(ui, true));
		first.textures_delta.clear();
		let mut inside = ctx.run_ui(over, |ui| view.paint_frame(ui, true));
		inside.textures_delta.clear();
		assert!(
			inside.platform_output.cursor_image.is_some(),
			"指针在画面上时应装远端系统光标"
		);

		let outside = egui::RawInput {
			screen_rect: Some(screen),
			focused: true,
			events: vec![egui::Event::PointerMoved(egui::pos2(10.0, 10.0))],
			..Default::default()
		};
		let mut output = ctx.run_ui(outside, |ui| view.paint_frame(ui, true));
		output.textures_delta.clear();
		assert!(
			output.platform_output.cursor_image.is_none(),
			"指针移出画面后必须撤掉远端光标位图"
		);
	}

	/// 「连不上」不能写成「已断开」。
	///
	/// 用户看到「远程桌面已断开」会以为刚才那条会话被踢掉了（然后去找管理员），
	/// 而实际多半是地址 / 端口 / 凭据写错——提示里的原因才是该看的东西。
	#[test]
	fn a_failed_connect_is_not_reported_as_a_disconnect() {
		assert_eq!(RdpView::ended_title(false), "无法连接远程桌面");
		assert_eq!(RdpView::ended_title(true), "远程桌面已断开");

		// 连不上的会话：状态里必须记住「从没有过画面」
		let ctx = egui::Context::default();
		let mut params = ConnectionParams::new("127.0.0.1", "daisy", "x");
		params.port = 1;
		let mut view = RdpView::new(
			"连不上".to_string(),
			params,
			None,
			daisy_core::model::DisplaySettings::default(),
			None,
			1.0,
		);

		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
		while !matches!(view.state, ViewState::Ended { .. }) && std::time::Instant::now() < deadline
		{
			view.poll(&ctx);
			std::thread::sleep(std::time::Duration::from_millis(20));
		}

		let ViewState::Ended { ever_live, .. } = &view.state else {
			panic!("连不上的会话应进入 Ended");
		};
		assert!(!ever_live, "一次都没出过画面，不该说「已断开」");
	}

	/// 标题已经说了失败，正文不该再来一句同名前缀。
	#[test]
	fn reason_body_drops_the_redundant_prefix() {
		assert_eq!(
			RdpView::reason_body(
				"RDP 连接失败：传输层失败（The connection transport layer failed.）"
			),
			"传输层失败（The connection transport layer failed.）"
		);
		assert_eq!(RdpView::reason_body("网络中断"), "网络中断");
		assert_eq!(RdpView::reason_body(""), "");
	}
}

/// 本地输入框拿到焦点后，RDP 视图必须让出键盘（含 Event::Paste）。
#[test]
fn focus_is_elsewhere_detects_text_edit_focus() {
	let ctx = egui::Context::default();
	let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
	let canvas = egui::Id::new("rdp-canvas");

	let mut field = String::new();
	let mut output = ctx.run_ui(
		egui::RawInput {
			screen_rect: Some(screen),
			..Default::default()
		},
		|ui| {
			let response = ui.add(egui::TextEdit::singleline(&mut field));
			response.request_focus();
		},
	);
	output.textures_delta.clear();
	assert!(
		focus_is_elsewhere(&ctx, canvas),
		"输入框聚焦时 RDP 画布不能认为键盘归自己"
	);

	// 焦点回到画布自己时不算「在别处」
	ctx.memory_mut(|memory| memory.request_focus(canvas));
	assert!(!focus_is_elsewhere(&ctx, canvas));
}

#[cfg(test)]
mod file_clipboard_tests {
	use super::text_branch_allowed;

	/// 同名但**内容不同**时不覆盖：加序号，各归各的。
	#[test]
	fn downloaded_files_dedupe_names() {
		let dir = tempfile::tempdir().expect("临时目录");
		let base = super::save_into(dir.path(), "报告.txt", b"first").expect("首次落盘");
		assert_eq!(base, dir.path().join("报告.txt"));

		let second = super::save_into(dir.path(), "报告.txt", b"second").expect("二次落盘");
		assert_eq!(second, dir.path().join("报告 (1).txt"), "内容不同才加序号");
		assert_eq!(std::fs::read(&base).unwrap(), b"first", "原文件不能被覆盖");
		assert_eq!(std::fs::read(&second).unwrap(), b"second");
	}

	/// 同名且**内容相同**时复用原文件，不生成 ` (1)`。
	///
	/// 真机反馈：反复复制同一批文件后下载目录里堆出 `hosts (1) (2) (3)`，
	/// 再粘回远端时名字就带着序号——用户以为「粘贴改了文件名」。
	#[test]
	fn identical_content_reuses_the_original_name() {
		let dir = tempfile::tempdir().expect("临时目录");
		let first =
			super::save_into(dir.path(), "hosts", b"127.0.0.1 localhost\n").expect("首次落盘");
		let again =
			super::save_into(dir.path(), "hosts", b"127.0.0.1 localhost\n").expect("再次落盘");

		assert_eq!(again, first, "内容一样就该复用同一个文件");
		let count = std::fs::read_dir(dir.path()).unwrap().count();
		assert_eq!(count, 1, "不该多出「hosts (1)」");
	}

	/// 开嗓只在「本地确实没有可传内容」时触发。
	///
	/// 前两版分别用 `files.is_none()` 与 `paths.is_empty()` 判断，都失灵：
	/// 前者因为 `readObjectsForClasses:@[NSURL]` 返回空数组而非 nil，
	/// 后者因为剪贴板会挂着已删除文件的死链接。
	#[test]
	fn arm_only_when_nothing_transferable() {
		assert!(super::should_arm(false, false), "本地没有可传内容必须开嗓");
		assert!(
			!super::should_arm(true, false),
			"真有文件要传时不能补空文本"
		);
		assert!(!super::should_arm(false, true), "本轮已上报过就别再补");
	}

	/// 剪贴板上的死链接（文件已被删/移走）要算作「没有内容」。
	///
	/// 真机 16:59:29 那次会话就挂在这种死链接上：`paths` 非空、
	/// 一个都读不出来，开嗓因此被挡住，远端复制从头到尾没反应。
	#[test]
	fn stale_file_links_count_as_nothing() {
		let paths = vec![std::path::PathBuf::from(
			"/nonexistent/daisy/definitely-missing.txt",
		)];
		assert!(
			super::collect_local_files(&paths).is_empty(),
			"不存在的路径必须被剔除，否则会被当成「有文件要传」"
		);
	}

	/// 全是控制字符/空白的「远端内容」不能写进系统剪贴板。
	///
	/// 为了让远端 rdpclip 开始监听，我们会主动上报一条空文本（见
	/// `Clipboard::arm`）；服务端会把它再广播回来，真机上的回波是
	/// 一个控制字符 `"\u{3}"`。原样写进剪贴板等于把用户刚截的图、
	/// 刚复制的文件悄悄清掉。
	#[test]
	fn control_only_remote_text_is_not_synced() {
		assert!(
			!super::worth_syncing("\u{3}"),
			"CF_LOCALE 残渣不能落进剪贴板"
		);
		assert!(!super::worth_syncing(""));
		assert!(!super::worth_syncing(" \r\n\t"));
		assert!(super::worth_syncing("b.txt"), "正常文本照旧同步");
		assert!(super::worth_syncing(" 中 "), "带空白但有实义的内容要保留");
	}

	/// 挂剪贴板的落盘：**每批一个目录、名字绝不改**。
	///
	/// 老实现落在「下载」目录，同名冲突只能靠 ` (1)` 序号区分，序号进了
	/// 文件名 → 用户粘出来就是 `b (4).txt`（真机反馈过）。
	/// 现在每批一个缓存子目录：跨批永不重名，文件名始终是远端原名，
	/// 而且用户目录（下载）里一个文件都不多。
	#[test]
	fn clipboard_save_keeps_remote_name_per_batch() {
		let root = tempfile::tempdir().expect("临时目录");

		// 两批各写一个**同名不同内容**的文件
		let batch1 = root.path().join("1");
		let batch2 = root.path().join("2");
		let first = super::save_for_clipboard(&batch1, "b.txt", b"old").expect("应能落盘");
		let second = super::save_for_clipboard(&batch2, "b.txt", b"new").expect("应能落盘");

		assert_eq!(first.file_name().unwrap().to_string_lossy(), "b.txt");
		assert_eq!(second.file_name().unwrap().to_string_lossy(), "b.txt");
		assert_ne!(first, second, "跨批必须是不同文件");
		assert_eq!(std::fs::read(&first).unwrap(), b"old", "旧批内容不能被覆盖");
		assert_eq!(std::fs::read(&second).unwrap(), b"new");

		// 同一批里同名同内容 → 复用，不产生第二份
		let again = super::save_for_clipboard(&batch2, "b.txt", b"new").expect("应能落盘");
		assert_eq!(again, second);
		assert_eq!(std::fs::read_dir(&batch2).unwrap().count(), 1);
	}

	/// 清旧批次：把中转目录里的历史子目录都干掉。
	#[test]
	fn clear_staging_removes_old_batches() {
		let root = tempfile::tempdir().expect("临时目录");
		let old = root.path().join("1000");
		let stale = root.path().join("2000");
		std::fs::create_dir_all(&old).unwrap();
		std::fs::create_dir_all(&stale).unwrap();
		std::fs::write(old.join("a.txt"), b"x").unwrap();

		super::clear_staging(root.path());

		assert!(!old.exists() && !stale.exists(), "旧批次都要清掉");
		assert!(root.path().exists(), "根目录本身不能删");
	}

	/// 过期兜底：昨天的批次删掉，今天的留着。
	///
	/// 用户复制完一个大文件、之后再没复制过时，只能靠这条把磁盘腾出来；
	/// 但当天那批**必须**留着——Finder 随时可能粘贴，文件没了就失败。
	#[test]
	fn sweep_expired_keeps_fresh_and_drops_old() {
		let root = tempfile::tempdir().expect("临时目录");
		let now_ms = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap()
			.as_millis() as u64;
		let fresh = root.path().join(now_ms.to_string());
		let old = root.path().join((now_ms - 3 * 86_400_000).to_string());
		std::fs::create_dir_all(&fresh).unwrap();
		std::fs::create_dir_all(&old).unwrap();
		std::fs::write(old.join("大镜像.iso"), b"x").unwrap();

		let removed = super::sweep_expired(root.path(), super::STAGING_MAX_AGE);

		assert_eq!(removed, 1, "只应删掉三天前那一批");
		assert!(fresh.exists(), "当天的批次不能被删");
		assert!(!old.exists());
	}

	/// 目录名不是时间戳（旧版本遗留的散文件）时不该被误删。
	#[test]
	fn sweep_expired_leaves_non_timestamp_names_alone() {
		let root = tempfile::tempdir().expect("临时目录");
		let dir = root.path().join("not-a-timestamp");
		std::fs::create_dir_all(&dir).unwrap();

		let removed = super::sweep_expired(root.path(), super::STAGING_MAX_AGE);

		assert_eq!(removed, 0);
		assert!(dir.exists());
	}

	/// 远端文件名的路径成分必须被剥掉——只落文件名，不越出目标目录。
	#[test]
	fn downloaded_name_strips_path_components() {
		for evil in ["..\\evil.exe", "/tmp/evil.sh", "..", ".", "a/b.txt"] {
			let name = evil
				.rsplit(['\\', '/'])
				.next()
				.filter(|s| !s.is_empty() && *s != "." && *s != "..")
				.unwrap_or("未命名");
			assert!(
				!name.contains('/') && !name.contains('\\') && name != ".." && name != ".",
				"{evil} 净化后仍带路径成分：{name}"
			);
		}
	}

	/// 剪贴板里是文件时，文本分支必须让路。
	///
	/// Finder 复制文件会**同时**写 `public.file-url` 与
	/// `public.utf8-plain-text`（arboard 读得到文件名）。两条都上报的话，
	/// 后发的文本格式列表把文件格式列表覆盖掉，远端桌面 Ctrl+V 就没反应了。
	#[test]
	fn text_branch_yields_to_files() {
		use crate::pasteboard_files::ClipboardFiles;

		let with_file = Some(ClipboardFiles {
			change_count: 1,
			paths: vec![std::path::PathBuf::from("/tmp/a.txt")],
			skipped: 0,
		});
		assert!(
			!text_branch_allowed(&with_file),
			"剪贴板里是文件时不许再报文本，否则文件列表被覆盖"
		);

		// 全是文件夹（带不过去）同样不报文本：报了远端只会粘出路径字符串
		let folder_only = Some(ClipboardFiles {
			change_count: 2,
			paths: Vec::new(),
			skipped: 1,
		});
		assert!(!text_branch_allowed(&folder_only), "复制文件夹时不许报文本");

		// 纯文本剪贴板（没读到任何文件对象）照旧
		assert!(text_branch_allowed(&None), "纯文本剪贴板必须仍然上报");

		// readObjects 返回空数组也是纯文本的正常形态
		let empty = Some(ClipboardFiles {
			change_count: 3,
			paths: Vec::new(),
			skipped: 0,
		});
		assert!(text_branch_allowed(&empty), "空文件列表不该挡住文本");
	}
}
