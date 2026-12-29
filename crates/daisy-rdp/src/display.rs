//! S8-64 动态分辨率：`disp`（Display Control）通道。
//!
//! ## 为什么 disp 比 cliprdr 麻烦
//!
//! cliprdr 是**静态通道**：拿着入口函数指针 `freerdp_channels_client_load_ex`
//! 一装就完事。disp 是 **DVC 插件**（`Microsoft::Windows::RDS::DisplayControl`），
//! 必须挂在 `drdynvc` 之下：
//!
//! ```text
//! settings.DynamicChannelArray 里有 "disp"
//!        ↓ drdynvc 通道打开时遍历
//! freerdp_load_channel_addin_entry("disp", …, FREERDP_ADDIN_CHANNEL_DYNAMIC)
//!        ↓ 查 CLIENT_STATIC_ADDIN_TABLE（生成的表里确实有 { "disp", "DVCPluginEntry" }）
//! disp_DVCPluginEntry(&entryPoints)  → 注册 listener
//!        ↓ 服务端接受通道
//! OnChannelConnected(name="Microsoft::Windows::RDS::DisplayControl", pInterface=DispClientContext*)
//! ```
//!
//! 有两处库模式不会自动做，必须自己补（在 `LoadChannels` 钩子里统一做，
//! 见 [`crate::freerdp::load_channels_trampoline`]，disp 与 rdpgfx 共用）：
//!
//! 1. **`freerdp_register_addin_provider`**：它只被 `freerdp_client_context_new`
//!    （`client/common/client.c:240`）调用过。我们不走高层 API，没有 provider 时
//!    `freerdp_load_channel_addin_entry` 会退化成 `dlopen` 找 `.so`——静态链接下必然失败，
//!    表现是「disp 通道静悄悄没注册」，没有任何报错。全局只有一个 provider，
//!    由 [`daisy_addin_provider`] 一处认 disp 与 rdpgfx 两个名字。
//! 2. **加载 drdynvc**：`freerdp_client_load_addins` 的 step 5 会做，我们同样不走它。
//!
//! ## 「通道已连接」怎么收：接管 drdynvc 回调（connect 返回后立即挂）
//!
//! FreeRDP core 在 `freerdp_channels_post_connect` 里把 drdynvc 的
//! `OnChannelConnected` 设成它自己的 `freerdp_drdynvc_on_channel_connected`
//! （client.c:555，内部转成 PubSub 事件发布）。我们在 **connect 返回之后、
//! 第一轮 pump 之前**把它换成 [`on_channel_connected_trampoline`]——
//! disp / rdpgfx 谁先连上都能收到。
//!
//! 为什么不能像 0.50.x 那样「每帧轮询接管」：rdpgfx 可能在第一轮 pump
//! 里就连接完成、早于接管——事件错过，图形管线永远不初始化，服务端
//! 已切到 GFX 的画面就一帧都出不来（表现为「已连接，等待首帧画面」
//! 卡死）。现在绑定发生在 connect 返回后的第一行代码，先于任何事件
//! 处理，时序上不可能错过。
//!
//! 为什么不走 PubSub 订阅（2026-12-29 定案）：`PubSub_Subscribe` 是
//! **variadic** 函数（`PubSub.c:127`，处理器经 `va_arg` 取出）。Windows
//! ARM64（MSVC）下 Rust 对 C variadic 调用的代码gen与 C 侧 `va_arg`
//! 的读取位置不匹配，存进事件表的是垃圾函数指针——订阅成功、connect
//! 期间第一次派发 ChannelConnected（client.c:542 对每个静态通道都会发）
//! 就跳垃圾指针 SEGV。真机 A/B：订阅开着必崩（`DAISY_NO_GFX=1` 下仍崩，
//! 排除 GFX 路径），跳过订阅则整场会话完好。macOS 的 AAPCS64 下 Rust
//! variadic 正确所以侥幸不崩。直挂字段指针赋值无任何 ABI 风险，
//! 故整体弃用 PubSub。
//!
//! `DrdynvcClientContext.custom` 已经被 core 占用（指向 `rdpChannels`），
//! 不能拿来放自己的状态，所以 disp 实例走模块级 `ACTIVE`——Daisy 同时
//! 只跑一个 RDP 会话。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use crate::error::{RdpError, Result};
use crate::ffi;

/// disp 的 DVC 通道名（`DISP_DVC_CHANNEL_NAME`）。
const DISP_CHANNEL: &std::ffi::CStr = c"Microsoft::Windows::RDS::DisplayControl";

/// `DISPLAY_CONTROL_MONITOR_PRIMARY`：告诉服务端这块是主显示器。
const MONITOR_PRIMARY: u32 = 1;

/// 当前活跃实例。回调只能拿到通道名与接口指针，回不到 Rust 侧，
/// 所以走模块级指针。Daisy 一次只有一个 RDP 会话。
static ACTIVE: AtomicPtr<DisplayControl> = AtomicPtr::new(std::ptr::null_mut());

/// drdynvc 上原本的 `OnChannelConnected`（FreeRDP core 设的），链式转发用。
///
/// 挂钩本身是全局的（disp 与 rdpgfx 都靠这条回调），所以放在模块级而不是
/// `DisplayControl` 里——display 是可选能力，rdpgfx 没有它也得能挂上。
static PREV_ON_CONNECTED: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// drdynvc 接口只取一次。
static BOUND: AtomicBool = AtomicBool::new(false);

/// 动态分辨率控制句柄。
pub struct DisplayControl {
	/// disp 通道连上后由回调填入。空 = 还没连上。
	disp: AtomicPtr<ffi::DispClientContext>,
}

impl Default for DisplayControl {
	fn default() -> Self {
		Self::new()
	}
}

impl std::fmt::Debug for DisplayControl {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("DisplayControl")
			.field("connected", &self.is_connected())
			.finish_non_exhaustive()
	}
}

impl DisplayControl {
	pub fn new() -> Self {
		Self {
			disp: AtomicPtr::new(std::ptr::null_mut()),
		}
	}

	/// disp 通道是否已经连上（可以发分辨率了）。
	pub fn is_connected(&self) -> bool {
		!self.disp.load(Ordering::Acquire).is_null()
	}

	/// 在 `connect` **之前**准备好 disp 通道。
	///
	/// 和剪贴板同理：`freerdp_connect` 会重建整个 `context->channels`，
	/// 连接后装会拿到 `CHANNEL_RC_ALREADY_CONNECTED`。
	///
	/// addin provider 注册与 drdynvc 装载在 `LoadChannels` 钩子里统一做
	/// （disp 与 rdpgfx 共用，见 [`crate::freerdp::load_channels_trampoline`]），
	/// 这里只宣告能力、加通道名、挂实例指针。
	pub fn prepare(&self, instance: &mut ffi::freerdp) -> Result<()> {
		// SAFETY: 引用参数保证 instance 有效；context 由 FreeRDP 持有。
		let context = unsafe { instance.context.as_ref() }
			.ok_or_else(|| RdpError::Gdi("context 为空，无法装 disp 通道".to_string()))?;
		let settings = context.settings;
		if settings.is_null() {
			return Err(RdpError::Gdi(
				"context->settings 为空，无法装 disp 通道".to_string(),
			));
		}

		// 宣告能力：GCC 报文里带 Display Control，并让 drdynvc 知道要开 disp。
		// SAFETY: settings 非空。
		unsafe {
			ffi::freerdp_settings_set_bool(
				settings,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_SupportDisplayControl,
				1,
			);
			// 名字必须是 DVC 通道名（服务端按这个名字认），不是短名 "disp"。
			let names = [DISP_CHANNEL.as_ptr()];
			let ok = ffi::freerdp_client_add_dynamic_channel(settings, names.len(), names.as_ptr());
			if ok == 0 {
				return Err(RdpError::Gdi("把 disp 加进动态通道表失败".to_string()));
			}
		}

		// 回调要能回到本实例。
		ACTIVE.store(std::ptr::from_ref(self).cast_mut(), Ordering::Release);
		tracing::info!("[分辨率] disp 动态通道待服务端打开");
		Ok(())
	}

	/// 请求远端把桌面切成 `width × height`，并带上远端 DPI 缩放 `dpi_scale`（百分比）。
	///
	/// `dpi_scale` 默认 100；「自动（适应本机 DPI）」模式在 Retina 上经 GCC
	/// 以 200 建立会话，之后的每次 disp 请求也带同一组比例，与 GCC 保持一致
	/// （对齐 Stacio / ironrdp 的做法）。
	///
	/// 关键约束：`DeviceScaleFactor` 只能是 **100 / 140 / 180**。规范规定
	/// 两个缩放字段任一非法时整组缩放都会被服务端忽略——2026-12-27 在
	/// korialuo-dev（Win10 19044）实测：`200/180` 生效（会话 200%），
	/// `200/100`、`200/140` 也生效，而 `200/200` 与 `150/140` 都退回 100%；
	/// 所以必须经 [`device_scale_factor`] 推导，不能把两者填成同一个值。
	///
	/// 实测同一会话里**只改 disp 布局的缩放字段不会改变 DPI**（任务栏高度
	/// 不变），DPI 在连接时由 GCC 决定；这里仍按同一比例下发，避免服务端
	/// 看到与 GCC 不一致的字段。
	///
	/// 通道还没连上时返回 [`RdpError::DisplayNotReady`]——**不当作故障**。
	/// 动态通道要等服务端在握手后才接受，连接初期请求必然早于它就绪，
	/// 上层收到这个变体应当静默重试（等 `DisplayReady` 之后重发）。
	pub fn set_size(&self, width: u32, height: u32, dpi_scale: u32) -> Result<()> {
		let disp = self.disp.load(Ordering::Acquire);
		if disp.is_null() {
			return Err(RdpError::DisplayNotReady);
		}
		// SAFETY: disp 是 disp 插件建的上下文，生命周期覆盖会话。
		let Some(send) = (unsafe { (*disp).SendMonitorLayout }) else {
			return Err(RdpError::Resize {
				reason: "disp 通道没有 SendMonitorLayout".to_string(),
			});
		};

		let mut layout = monitor_layout(width, height, dpi_scale);
		// SAFETY: disp 非空；layout 在调用期间有效。
		let rc = unsafe { send(disp, 1, &mut layout) };
		if rc != 0 {
			return Err(RdpError::Resize {
				reason: format!("发送分辨率请求失败（返回 {rc}）"),
			});
		}
		tracing::info!(
			"[分辨率] 已请求远端切到 {width}×{height}（DPI {}%）",
			layout.DesktopScaleFactor
		);
		Ok(())
	}
}

/// 重置会话级的通道绑定状态（断开 / 重新连接前调用）。
///
/// `BOUND` / `PREV_ON_CONNECTED` 是**全局**静态，但 drdynvc 上下文是
/// **每个会话**一个新的（`freerdp_connect` 内部重建 `context->channels`）。
/// 不重置的后果（2026-12-29 真机重连回归）：第一场会话把 `BOUND` 置 true
/// 后，第二场会话的 [`bind_channel_events`] 命中锁存直接返回、新的
/// drdynvc 上下文根本没挂我们的回调 → disp / rdpgfx 连接事件永远收不到
/// → GFX 管线不初始化 → 服务端切到 GFX 的画面一帧都出不来，表现为
/// 「已连接，等待首帧画面」一直转圈。
///
/// 在 `PostDisconnect` 与每次 `connect` 前各调一次：前者收尾清场，
/// 后者兜底（连接失败可能不触发 PostDisconnect）。
pub fn reset_channel_binding() {
	BOUND.store(false, Ordering::Release);
	PREV_ON_CONNECTED.store(std::ptr::null_mut(), Ordering::Release);
}

/// 接管 drdynvc 的「通道已连接」回调：disp 与 rdpgfx 的统一分发入口。
///
/// **在 `freerdp_connect` 成功返回后立刻调一次**（pump 循环里发现没绑上
/// 也可以再调，幂等）——必须先于第一轮事件处理，否则第一轮 pump 里
/// 连接完成的 rdpgfx 会错过（见模块文档的竞态说明）。
///
/// drdynvc 接口在 `freerdp_channels_post_connect`（连接内部）就挂好了
/// （client.c:549-559），所以 connect 返回后必然能取到；返回 `false`
/// 表示还没取到（drdynvc 没装上），pump 循环里可重试。
///
/// 不走 PubSub 订阅的原因见模块文档：variadic 在 MSVC ARM64 下的
/// Rust/C ABI 不匹配，真机必崩。
pub fn bind_channel_events(instance: &mut ffi::freerdp) -> bool {
	if BOUND.load(Ordering::Acquire) {
		return true;
	}
	// SAFETY: 引用参数保证 instance 有效。
	let Some(context) = (unsafe { instance.context.as_ref() }) else {
		return false;
	};
	let channels = context.channels;
	if channels.is_null() {
		return false;
	}
	// SAFETY: channels 非空；"drdynvc" 是静态通道名。
	let interface = unsafe {
		ffi::freerdp_channels_get_static_channel_interface(channels, c"drdynvc".as_ptr())
	};
	if interface.is_null() {
		// 通道还没建好——正常，等下一轮 pump 再试
		return false;
	}
	// SAFETY: drdynvc 建的就是 DrdynvcClientContext
	// （FreeRDP 自己在 client.c:549 也是这么转的）。
	let drdynvc = unsafe { &mut *(interface as *mut ffi::DrdynvcClientContext) };
	// 链式：先存原回调（core 设为 freerdp_drdynvc_on_channel_connected），
	// 再换成我们的——直接覆盖会掐断 FreeRDP 自己的通道事件分发。
	PREV_ON_CONNECTED.store(
		drdynvc
			.OnChannelConnected
			.map_or(std::ptr::null_mut(), |f| f as *mut c_void),
		Ordering::Release,
	);
	drdynvc.OnChannelConnected = Some(on_channel_connected_trampoline);
	BOUND.store(true, Ordering::Release);
	tracing::info!("[通道] 已接管 drdynvc 的通道连接回调（disp / rdpgfx 共用）");
	true
}

/// drdynvc 的「通道已连接」回调。
///
/// disp 与 rdpgfx 都从这里进；其余名字只链式转发给 FreeRDP core 原处理。
///
/// SAFETY: 由 FreeRDP 在通道连接时调用；`name` 是 NUL 结尾的 C 串。
unsafe extern "C" fn on_channel_connected_trampoline(
	context: *mut ffi::DrdynvcClientContext,
	name: *const std::os::raw::c_char,
	p_interface: *mut c_void,
) -> ffi::UINT {
	let mut rc = 0;
	if !name.is_null() {
		// SAFETY: name 由 FreeRDP 传入，NUL 结尾。
		let current = unsafe { std::ffi::CStr::from_ptr(name) };
		if current == DISP_CHANNEL {
			let display = ACTIVE.load(Ordering::Acquire);
			if let Some(display) = unsafe { display.as_ref() } {
				tracing::info!("[分辨率] disp 通道已连接，可以调整分辨率了");
				display.disp.store(
					p_interface.cast::<ffi::DispClientContext>(),
					Ordering::Release,
				);
			}
		} else if current == crate::gfx::GFX_CHANNEL {
			tracing::info!("[画面] rdpgfx 通道已连接，接管画面更新");
			// SAFETY: p_interface 是 rdpgfx 插件创建的 RdpgfxClientContext。
			crate::gfx::on_channel_connected(p_interface.cast());
		}
		// 链式转发给 FreeRDP core 原来的处理（它转成 PubSub 事件）。
		let prev = PREV_ON_CONNECTED.load(Ordering::Acquire);
		if !prev.is_null() {
			// SAFETY: prev 是 core 设的同签名函数指针。
			let prev: unsafe extern "C" fn(
				*mut ffi::DrdynvcClientContext,
				*const std::os::raw::c_char,
				*mut c_void,
			) -> ffi::UINT = unsafe { std::mem::transmute(prev) };
			rc = unsafe { prev(context, name, p_interface) };
		}
	}
	rc
}

/// `DesktopScaleFactor` → 规范允许的 `DeviceScaleFactor`（100 / 140 / 180）。
///
/// 设备因子是硬件基线：低于 140 → 100，低于 180 → 140，其余 → 180
/// （与 ironrdp `DeviceScaleFactor::from_desktop_scale_factor` 一致）。
pub(crate) fn device_scale_factor(desktop_scale_percent: u32) -> u32 {
	if desktop_scale_percent >= 180 {
		180
	} else if desktop_scale_percent >= 140 {
		140
	} else {
		100
	}
}

/// 构造单显示器（主屏、横向）的 disp 布局。
///
/// 物理尺寸按 96 DPI 基准从像素折算；2026-12-27 实测它与缩放是否被兑现
/// 无关（填 0/0 或原始毫米都生效），保留自洽的值。
fn monitor_layout(width: u32, height: u32, dpi_scale: u32) -> ffi::DISPLAY_CONTROL_MONITOR_LAYOUT {
	let dpi_scale = dpi_scale.clamp(100, 500);
	ffi::DISPLAY_CONTROL_MONITOR_LAYOUT {
		Flags: MONITOR_PRIMARY,
		Left: 0,
		Top: 0,
		Width: width,
		Height: height,
		PhysicalWidth: physical_mm(width),
		PhysicalHeight: physical_mm(height),
		Orientation: 0, // 横向
		DesktopScaleFactor: dpi_scale,
		DeviceScaleFactor: device_scale_factor(dpi_scale),
	}
}

impl Drop for DisplayControl {
	fn drop(&mut self) {
		// 别让全局指针悬空——会话结束后回调不该再进来。
		let _ = ACTIVE.compare_exchange(
			std::ptr::from_ref(self).cast_mut(),
			std::ptr::null_mut(),
			Ordering::AcqRel,
			Ordering::Relaxed,
		);
	}
}

/// 像素 → 毫米（按 Windows 的 96 DPI 基准折算）。
///
/// 不能照抄官方客户端的 75 DPI 约定（`xf_disp.c:216`）：真机
/// （Windows Server 2019）实测，物理尺寸必须与布局声称的缩放自洽
/// （缩放恒 100），否则服务端把整个布局静默丢弃。
pub(crate) fn physical_mm(px: u32) -> u32 {
	(f64::from(px) / 96.0 * 25.4).round() as u32
}

/// `FREERDP_ADDIN_CHANNEL_DYNAMIC`（`include/freerdp/addin.h:37`）。
const ADDIN_CHANNEL_DYNAMIC: ffi::DWORD = 0x0000_2000;

/// 我们自己当 addin provider：回答 disp 与 rdpgfx 两个动态通道插件。
///
/// FreeRDP 只在自己没找到插件时才用这个 provider；返回空指针表示「不认识」。
///
/// **不能直接用 FreeRDP 的 `freerdp_channels_load_static_addin_entry`**：
/// 它引用的 `CLIENT_STATIC_ADDIN_TABLE` 会把每个已编译通道的 .o
/// 一起拖进链接，其中 remdesk 引用了几个没人提供的辅助符号，
/// 结果是整个二进制链接失败。我们自己当 provider，只回答这两支。
///
/// 注册在 `LoadChannels` 钩子里统一做（全局只有一个 provider，
/// 必须一处注册同时认两个名字，后注册的会覆盖前面的）。
///
/// SAFETY: 由 FreeRDP 在 `dvcman_load_addin` 里调用，`psz_name` 是 NUL 结尾串。
pub(crate) unsafe extern "C" fn daisy_addin_provider(
	psz_name: ffi::LPCSTR,
	_psz_subsystem: ffi::LPCSTR,
	_psz_type: ffi::LPCSTR,
	flags: ffi::DWORD,
) -> ffi::PVIRTUALCHANNELENTRY {
	if psz_name.is_null() || (flags & ADDIN_CHANNEL_DYNAMIC) == 0 {
		return None;
	}
	// SAFETY: psz_name 由 FreeRDP 传入，NUL 结尾。
	let name = unsafe { std::ffi::CStr::from_ptr(psz_name) };
	// disp / rdpgfx 的入口签名都是 `UINT(*)(IDRDYNVC_ENTRY_POINTS*)`，与通道
	// 入口的通用函数指针类型不同，但 C 里都只是地址——按地址转
	// （`PVIRTUALCHANNELENTRY` 本身就是 `Option<fn>`，这里一次转到位）。
	let entry: *const c_void = if name == DISP_CHANNEL {
		ffi::disp_DVCPluginEntry as *const c_void
	} else if name == crate::gfx::GFX_CHANNEL {
		ffi::rdpgfx_DVCPluginEntry as *const c_void
	} else {
		return None;
	};
	// SAFETY: 两者都是函数指针，宽度一致（8 字节）。
	unsafe { std::mem::transmute::<*const c_void, ffi::PVIRTUALCHANNELENTRY>(entry) }
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 断开 / 重连必须清掉通道绑定锁存——否则第二场会话的 drdynvc
	/// 上下文不会被接管，画面永远等不到首帧（2026-12-29 真机重连回归）。
	#[test]
	fn reset_channel_binding_clears_latches() {
		BOUND.store(true, Ordering::Release);
		PREV_ON_CONNECTED.store(usize::MAX as *mut c_void, Ordering::Release);
		reset_channel_binding();
		assert!(!BOUND.load(Ordering::Acquire));
		assert!(PREV_ON_CONNECTED.load(Ordering::Acquire).is_null());
	}

	/// 物理尺寸按 96 DPI 基准折算。
	#[test]
	fn physical_size_uses_96_dpi() {
		assert_eq!(physical_mm(1920), 508);
		assert_eq!(physical_mm(1280), 339);
		assert_eq!(physical_mm(732), 194);
	}

	/// `DeviceScaleFactor` 只能落进规范允许的 100 / 140 / 180。
	///
	/// 两者填成同一个值（如 200/200）会被 Windows 当成非法组合整组忽略，
	/// 这正是之前「DPI 字段无效」的根因（2026-12-27 真机复测）。
	#[test]
	fn device_factor_is_derived_from_desktop_factor() {
		assert_eq!(device_scale_factor(100), 100);
		assert_eq!(device_scale_factor(139), 100);
		assert_eq!(device_scale_factor(140), 140);
		assert_eq!(device_scale_factor(179), 140);
		assert_eq!(device_scale_factor(180), 180);
		assert_eq!(device_scale_factor(200), 180);
		assert_eq!(device_scale_factor(500), 180);
	}

	/// 布局里的缩放字段随请求下发，且始终是一对合法组合。
	#[test]
	fn monitor_layout_carries_dpi_scale() {
		let natural = monitor_layout(2560, 1600, 100);
		assert_eq!(
			(natural.DesktopScaleFactor, natural.DeviceScaleFactor),
			(100, 100)
		);
		let retina = monitor_layout(2560, 1600, 200);
		assert_eq!(
			(retina.DesktopScaleFactor, retina.DeviceScaleFactor),
			(200, 180)
		);
		assert_eq!((retina.Width, retina.Height), (2560, 1600));
		// 越界值夹进 100..=500，不会把非法缩放写进布局
		let clamped = monitor_layout(1280, 800, 900);
		assert_eq!(clamped.DesktopScaleFactor, 500);
		assert_eq!(clamped.DeviceScaleFactor, 180);
	}

	/// provider 只回答 disp 与 rdpgfx，别的名字一律「不认识」。
	///
	/// 返回非空会让 FreeRDP 拿错误的入口去初始化通道——
	/// 那种错误在运行期表现成莫名其妙的通道崩溃，所以要在这一层挡住。
	#[test]
	fn provider_only_answers_known_dynamic_channels() {
		// SAFETY: 传进去的都是 static 的 NUL 结尾串。
		let call = |name: &std::ffi::CStr, flags: ffi::DWORD| unsafe {
			daisy_addin_provider(name.as_ptr(), std::ptr::null(), std::ptr::null(), flags)
		};
		assert!(
			call(DISP_CHANNEL, ADDIN_CHANNEL_DYNAMIC).is_some(),
			"disp + DYNAMIC 必须给入口"
		);
		assert!(
			call(crate::gfx::GFX_CHANNEL, ADDIN_CHANNEL_DYNAMIC).is_some(),
			"rdpgfx + DYNAMIC 必须给入口"
		);
		assert!(
			call(c"cliprdr", ADDIN_CHANNEL_DYNAMIC).is_none(),
			"别的通道不能碰"
		);
		assert!(
			call(DISP_CHANNEL, 0).is_none(),
			"没有 DYNAMIC 标志时不回答（静态通道走 load_ex，不经 provider）"
		);
		// SAFETY: 空指针是 provider 必须能承受的输入（FreeRDP 可能传 NULL name）
		assert!(
			unsafe {
				daisy_addin_provider(
					std::ptr::null(),
					std::ptr::null(),
					std::ptr::null(),
					ADDIN_CHANNEL_DYNAMIC,
				)
			}
			.is_none()
		);
	}

	/// 通道没连上时 `set_size` 必须报错，不能静默吞掉。
	///
	/// 「点了没反应」是最难查的一类问题：界面以为发了，远端什么都没收到。
	#[test]
	fn set_size_before_channel_is_an_error() {
		let display = DisplayControl::new();
		assert!(!display.is_connected());
		assert!(
			display.set_size(1280, 800, 100).is_err(),
			"通道没连上就该报错，让界面能提示"
		);
	}
}
