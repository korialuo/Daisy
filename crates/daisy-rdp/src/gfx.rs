//! GFX 图形管线：`rdpgfx`（`Microsoft::Windows::RDS::Graphics`）动态通道。
//!
//! ## 为什么必须要它（弱网优化）
//!
//! 没有 GFX 时，服务端只能走**老式 GDI 位图更新**：每个脏区域按 32bpp
//! 原始位图逐块（64×64 小块）发。弱网下这些块一点点爬进来，视觉上就是
//! 「一行一行方块逐行更新」，慢且明显。
//!
//! 协商到 GFX 能力后，服务端改发 **RemoteFX / progressive 编码流**：
//! 有损渐进、压缩率高得多，弱网下同等画面体积只有裸位图的零头，
//! 且能按可用带宽自适应调整质量。
//!
//! ## H264 不用管
//!
//! FreeRDP 编译时 `WITH_FFMPEG=OFF`（静态库没有 H264 解码器），rdpgfx
//! 就**不会宣告** H264 能力（`rdpgfx_main.c` 里相关 caps 都在
//! `#ifdef WITH_GFX_H264` 里），服务端自动退到纯 CPU 可解的
//! RemoteFX/progressive——所以这里不需要（也不能）设置 `GfxH264`。
//!
//! ## 解出来的画面怎么进主缓冲
//!
//! GFX 解码出的是**独立的 surface**，不会自动出现在 `gdi->primary_buffer`
//! 里。`gdi_graphics_pipeline_init`（官方 SDL/Xcode 客户端同款）把 GFX 的
//! 表面更新接进软件 GDI 的主缓冲：surface 落到哪块，就往主缓冲的对应
//! 区域合并、并集进 invalid rect——之后 [`crate::freerdp`] 的
//! `end_paint_trampoline` 照常整屏拷贝 + 脏矩形上送，下游完全无感。
//!
//! ## 生命周期
//!
//! - `prepare`：`LoadChannels` 钩子里调用（连接前宣告通道）。
//! - `note_context`：`PostConnect` 里 gdi_init 之后记下 context——
//!   `DrdynvcClientContext` 里拿不到 `rdpContext`，回调只能从模块级静态
//!   回查（Daisy 同时只跑一个会话，与 [`crate::display`] 同一套约定）。
//! - `on_channel_connected`：rdpgfx 通道连上（经 display.rs 的 drdynvc
//!   回调转发），初始化图形管线。
//! - `shutdown`：`PostDisconnect` 里调用，只清模块级指针。**不调
//!   `gdi_graphics_pipeline_uninit`**——插件收尾（晚于 gdi_free）还要经
//!   gdi 回调释放 surface / cache，依赖 codecs 与 mux 存活，详见
//!   [`shutdown`] 的文档。
//!
//! 连接失败不拖垮会话：GFX 装不上时服务端继续发裸位图，画面只是退回
//! 原来的样子，不会黑屏。

use std::sync::atomic::{AtomicPtr, Ordering};

use crate::error::{RdpError, Result};
use crate::ffi;

/// rdpgfx 的 DVC 通道名（`RDPGFX_DVC_CHANNEL_NAME`）。
pub(crate) const GFX_CHANNEL: &std::ffi::CStr = c"Microsoft::Windows::RDS::Graphics";

/// 当前会话的 `rdpContext`（PostConnect 后有效）。回调里回查 gdi 用。
static RDP_CONTEXT: AtomicPtr<ffi::rdpContext> = AtomicPtr::new(std::ptr::null_mut());

/// 当前会话的 `RdpgfxClientContext`（rdpgfx 通道连上后有效）。
static GFX: AtomicPtr<ffi::RdpgfxClientContext> = AtomicPtr::new(std::ptr::null_mut());

/// 在 `connect` **之前**宣告 GFX 能力与通道。
///
/// 和 disp 同理：`freerdp_connect` 会重建 `context->channels`，
/// 通道宣告必须在 `LoadChannels` 钩子里做。
///
/// ## 应急开关
///
/// `DAISY_NO_GFX=1` 时整个函数 no-op：不宣告 GFX 能力、不加通道，
/// 服务端只能发裸位图更新（慢，但绕开整条 GFX 解码/接管路径）。
/// 用于真机排查「是不是 GFX 路径把会话搞崩」——不开它复现、开了它
/// 不复现，即可锁定 GFX。
pub fn prepare(instance: &mut ffi::freerdp) -> Result<()> {
	if std::env::var("DAISY_NO_GFX").ok().as_deref() == Some("1") {
		tracing::info!("[画面] DAISY_NO_GFX=1，跳过 GFX 管线宣告，画面走裸位图更新");
		return Ok(());
	}
	// SAFETY: 引用参数保证 instance 有效；context 由 FreeRDP 持有。
	let context = unsafe { instance.context.as_ref() }
		.ok_or_else(|| RdpError::Gdi("context 为空，无法装 GFX 通道".to_string()))?;
	let settings = context.settings;
	if settings.is_null() {
		return Err(RdpError::Gdi("settings 为空，无法装 GFX 通道".to_string()));
	}

	// SAFETY: settings 非空。
	unsafe {
		let ok = ffi::freerdp_settings_set_bool(
			settings,
			ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_SupportGraphicsPipeline,
			1,
		);
		if ok == 0 {
			return Err(RdpError::Gdi("宣告 GFX 能力失败".to_string()));
		}
		// 名字必须是 DVC 通道名（服务端按这个名字认），不是短名 "rdpgfx"。
		let names = [GFX_CHANNEL.as_ptr()];
		let ok = ffi::freerdp_client_add_dynamic_channel(settings, names.len(), names.as_ptr());
		if ok == 0 {
			return Err(RdpError::Gdi("把 rdpgfx 加进动态通道表失败".to_string()));
		}
	}
	tracing::info!("[画面] GFX 图形管线已宣告（弱网下改发 RemoteFX/progressive 编码流）");
	Ok(())
}

/// `PostConnect` 里 gdi_init 成功后调用：记下 context，供 GFX 回调回查 gdi。
///
/// 重复调用只是覆盖；断开后 `shutdown` 清掉。
pub(crate) fn note_context(context: *mut ffi::rdpContext) {
	RDP_CONTEXT.store(context, Ordering::Release);
}

/// rdpgfx 通道已连上：把 GFX 解码输出接进软件 GDI 主缓冲。
///
/// 由 [`crate::display`] 的 drdynvc「通道已连接」转发调进来。
pub(crate) fn on_channel_connected(gfx_ctx: *mut ffi::RdpgfxClientContext) {
	let context = RDP_CONTEXT.load(Ordering::Acquire);
	if context.is_null() {
		tracing::warn!("[画面] rdpgfx 连上但还没有会话 context，忽略");
		return;
	}
	// SAFETY: context 是 PostConnect 记下的有效指针。
	let gdi = unsafe { (*context).gdi };
	if gdi.is_null() {
		tracing::warn!("[画面] rdpgfx 连上但 gdi 未初始化，忽略");
		return;
	}
	// SAFETY: gdi 有效；gfx_ctx 由 rdpgfx 插件创建，生命周期覆盖会话。
	let ok = unsafe { ffi::gdi_graphics_pipeline_init(gdi, gfx_ctx) };
	if ok == 0 {
		tracing::warn!("[画面] GFX 管线初始化失败，画面退回裸位图更新");
		// init 失败不等于「什么都没装」：上游实现是先挂满全部 gdi 回调，
		// 再建 codecs、最后才 InitializeCriticalSection(&gfx->mux)。中途
		// 返回 FALSE 时回调仍在、mux 未初始化——服务端紧接着的
		// ResetGraphics / SurfaceCommand 会对垃圾内存 EnterCriticalSection
		// （卡死）或打在半成品 codecs 上（崩溃），正好是「先卡住后崩溃」。
		// 这里把 gdi 注册的回调全部摘掉：rdpgfx 的 IFCALL 判空后自然跳过，
		// 画面退回裸位图更新，插件收尾也不再有 gdi 回调可走。
		unsafe { unbind_gdi_callbacks(gdi, gfx_ctx) };
		return;
	}
	GFX.store(gfx_ctx, Ordering::Release);
	tracing::info!("[画面] GFX 管线已接管画面更新");
}

/// 把 `gdi_graphics_pipeline_init` 注册的 gdi 回调全部清空。
///
/// 只清 gdi 侧字段：`GetSurfaceIds` / `SetSurfaceData` / `GetSurfaceData` /
/// `SetCacheSlotData` / `GetCacheSlotData` / `CapsAdvertise` /
/// `FrameAcknowledge` / `CacheImportOffer` / `QoeFrameAcknowledge` /
/// `OnOpen` / `OnClose` 是 rdpgfx 插件自己装的（`init_plugin_cb`），动了
/// 插件就瘫了。`custom` 归零、`gdi->gfx` 断开，插件收尾（`free_surfaces` /
/// `evict_cache_slots`）的 IFCALL 判空后跳过 gdi 清理，surface / cache 的
/// 插件侧数据由插件自己释放，安全。
///
/// SAFETY: `gdi` / `gfx_ctx` 有效（刚被调用方判空）。
unsafe fn unbind_gdi_callbacks(gdi: *mut ffi::rdpGdi, gfx_ctx: *mut ffi::RdpgfxClientContext) {
	// SAFETY: 两个指针均非空，字段写入是普通内存操作。
	unsafe {
		let g = &mut *gdi;
		g.gfx = std::ptr::null_mut();
		let gfx = &mut *gfx_ctx;
		gfx.custom = std::ptr::null_mut();
		gfx.ResetGraphics = None;
		gfx.StartFrame = None;
		gfx.EndFrame = None;
		gfx.SurfaceCommand = None;
		gfx.DeleteEncodingContext = None;
		gfx.CreateSurface = None;
		gfx.DeleteSurface = None;
		gfx.SolidFill = None;
		gfx.SurfaceToSurface = None;
		gfx.SurfaceToCache = None;
		gfx.CacheToSurface = None;
		gfx.CacheImportReply = None;
		gfx.ImportCacheEntry = None;
		gfx.ExportCacheEntry = None;
		gfx.EvictCacheEntry = None;
		gfx.MapSurfaceToOutput = None;
		gfx.MapSurfaceToWindow = None;
		gfx.MapSurfaceToScaledOutput = None;
		gfx.MapSurfaceToScaledWindow = None;
		gfx.UpdateSurfaces = None;
		gfx.MapWindowForSurface = None;
		gfx.UnmapWindowForSurface = None;
		gfx.UpdateSurfaceArea = None;
	}
}

/// `PostDisconnect`：清空会话指针。
///
/// **绝不能在这里调 `gdi_graphics_pipeline_uninit`**——它释放
/// `gfx->codecs` 并 `DeleteCriticalSection(&gfx->mux)`，但 FreeRDP 的收尾
/// 顺序是：PostDisconnect（这里）→ `gdi_free` → `freerdp_channels_close`
/// （插件收尾）。插件收尾（`rdpgfx_main.c` 的 terminated 路径）仍会遍历
/// surface / cache 并回调 `gdi_DeleteSurface` / `gdi_EvictCacheEntry`，
/// 这两个 gdi 回调内部要用 **还活着的 `codecs`（progressive 上下文）和
/// `mux`（临界区）**。提前 uninit 就是「每次断开必崩」的 use-after-free
/// ——2026-12-28 Windows 真机断网崩溃的根因。官方桌面客户端没这个问题，
/// 因为它们在通道断开回调里 uninit、进程退出前从不 gdi_free；我们遵循
/// FreeRDP 库模式的 PostConnect/PostDisconnect 约定（gdi_init / gdi_free），
/// 生命周期正好相反，所以 uninit 只能整个跳过。
///
/// 代价：每次会话结束泄漏一个 codecs 结构与一个未删除的临界区（KB 级），
/// 换取插件侧正确释放 surface 位图与 tile 缓存（否则两者全漏）。
pub(crate) fn shutdown() {
	GFX.store(std::ptr::null_mut(), Ordering::Release);
	RDP_CONTEXT.store(std::ptr::null_mut(), Ordering::Release);
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 空会话上 shutdown 必须是 no-op——重复调用 / 没连上过都要安全。
	#[test]
	fn shutdown_without_session_is_noop() {
		shutdown();
		shutdown();
	}

	/// 没有会话 context 时回调必须直接忽略，不能碰空指针。
	#[test]
	fn connected_without_context_is_ignored() {
		on_channel_connected(std::ptr::null_mut());
		assert!(GFX.load(Ordering::Acquire).is_null());
	}

	/// 通道名必须与服务端认的 DVC 名字一致。
	#[test]
	fn channel_name_matches_protocol() {
		assert_eq!(
			GFX_CHANNEL.to_str().expect("ASCII"),
			"Microsoft::Windows::RDS::Graphics"
		);
	}

	/// `shutdown` 总会清空两个静态指针——重复断开时不能残留上一场会话。
	/// （不塞真实指针进来测：那需要完整的 FreeRDP 会话，集成验证走运行期。）
	#[test]
	fn shutdown_clears_statics() {
		shutdown();
		assert!(RDP_CONTEXT.load(Ordering::Acquire).is_null());
		assert!(GFX.load(Ordering::Acquire).is_null());
	}

	/// 管线初始化失败后的回调摘除：gdi 侧字段必须清空（custom / gdi->gfx
	/// 断开、回调归 None），插件自装的字段绝不能动——动了插件就瘫了。
	#[test]
	fn unbind_clears_gdi_callbacks_only() {
		unsafe extern "C" fn dummy_update_surfaces(
			_context: *mut ffi::RdpgfxClientContext,
		) -> ffi::UINT {
			0
		}
		unsafe extern "C" fn dummy_surface_command(
			_context: *mut ffi::RdpgfxClientContext,
			_cmd: *const ffi::RDPGFX_SURFACE_COMMAND,
		) -> ffi::UINT {
			0
		}
		unsafe extern "C" fn dummy_get_surface_data(
			_context: *mut ffi::RdpgfxClientContext,
			_surface_id: ffi::UINT16,
		) -> *mut core::ffi::c_void {
			std::ptr::null_mut()
		}
		unsafe {
			let mut gdi: ffi::rdpGdi = std::mem::zeroed();
			let mut gfx: ffi::RdpgfxClientContext = std::mem::zeroed();
			gfx.custom = usize::MAX as *mut core::ffi::c_void;
			gfx.UpdateSurfaces = Some(dummy_update_surfaces);
			gfx.SurfaceCommand = Some(dummy_surface_command);
			// 插件自装的字段：必须是有效值，摘除后仍原样保留。
			gfx.GetSurfaceData = Some(dummy_get_surface_data);
			gdi.gfx = &mut gfx;

			unbind_gdi_callbacks(&mut gdi, &mut gfx);

			assert!(gdi.gfx.is_null());
			assert!(gfx.custom.is_null());
			assert!(gfx.UpdateSurfaces.is_none());
			assert!(gfx.SurfaceCommand.is_none());
			assert!(gfx.GetSurfaceData.is_some(), "插件自装字段不能被摘除");
		}
	}
}
