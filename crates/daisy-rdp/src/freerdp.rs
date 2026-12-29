//! FreeRDP 库模式封装：实例生命周期 + 回调 trampoline。
//!
//! 对应 STEPS.md 步骤 58。
//!
//! ## 生命周期（RAII）
//!
//! ```text
//!   RdpClient::new
//!     └─ freerdp_new()                分配实例
//!     └─ 设置 ContextSize = sizeof(rdpContext) + sizeof(usize)
//!     └─ freerdp_context_new()        分配 context，触发 ContextNew 回调
//!
//!   RdpClient::connect()
//!     └─ 写入 settings（host/port/user/...）
//!     └─ freerdp_connect()            触发 PreConnect → 握手 → PostConnect
//!
//!   Drop
//!     └─ freerdp_disconnect()         若已连接
//!     └─ freerdp_context_free()       释放 context
//!     └─ freerdp_free()               释放实例
//! ```
//!
//! ## 回调 trampoline
//!
//! FreeRDP 在自己的工作线程里回调 `PreConnect` / `PostConnect` / `BeginPaint` /
//! `EndPaint` / `DesktopResize`。这些回调收到的是 `rdpContext*`，我们要在
//! 其扩展内存里找回 Rust 侧的 [`ClientState`]。
//!
//! 做法：`ContextSize` 设为 `sizeof(rdpContext) + sizeof(usize)`，多出来的
//! 那段存一个 `*mut ClientState`。trampoline 里按偏移取回，转回 `&ClientState`。
//!
//! 线程安全：`ClientState` 用 `Arc` 包裹、内部字段用原子量或 `Mutex`，
//! 保证跨线程（FreeRDP 工作线程 ↔ 我们的消费线程）访问安全。

use std::mem;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cursor::{CursorBitmap, CursorSprite, decode};
use crate::display::physical_mm;
use crate::error::{RdpError, Result};
use crate::ffi;
use crate::input::InputEvent;

/// FreeRDP 的 `PROXY_TYPE_NONE`——关掉代理，否则本机代理会劫持 RDP 流量。
const PROXY_TYPE_NONE: u32 = 0;
/// FreeRDP 的 `PROXY_TYPE_HTTP`（HTTP CONNECT 代理，`settings_types.h:510`）。
const PROXY_TYPE_HTTP: u32 = 1;
/// FreeRDP 的 `PROXY_TYPE_SOCKS`（SOCKS5 代理，`settings_types.h:511`）。
///
/// 设了非 NONE 的代理类型后，FreeRDP 传输层只拨代理
/// （`transport.c::transport_connect` → `proxy_prepare`/`proxy_connect`）：
/// 代理拨不通时 `freerdp_connect` 直接失败，**没有直连回退**。
const PROXY_TYPE_SOCKS: u32 = 2;
/// `PIXEL_FORMAT_XRGB32` 的数值。XRGB32 在内存里是 `X,R,G,B`。
///
/// FreeRDP 里它是**宏**而非常量，bindgen 导不出宏，只能在这里按定义复刻：
///
/// ```c
/// #define FREERDP_PIXEL_FORMAT(_bpp, _type, _a, _r, _g, _b) \
///     ((_bpp << 24) | (_type << 16) | (_a << 12) | (_r << 8) | (_g << 4) | (_b))
/// #define PIXEL_FORMAT_XRGB32 \
///     FREERDP_PIXEL_FORMAT(32, FREERDP_PIXEL_FORMAT_TYPE_ARGB /* = 1 */, 0, 8, 8, 8)
/// ```
///
/// 名字里是 X 而 type 是 ARGB：`_a = 0` 正表示该字节（X）不参与合成。
///
/// ⚠️ 这里**曾经写成 `0x00000000`**——那恰好是 `PIXEL_FORMAT_NONE` 的值，
/// 于是 `gdi_init` 把目标格式判成 UNKNOWN、PostConnect 直接失败
/// （实测报 `ERRCONNECT_POST_CONNECT_FAILED` 且日志里
/// `Local framebuffer format UNKNOWN`）。手写常量必须对着头文件算，
/// 不能凭印象填——见 `pixel_format_matches_the_header` 单测。
const PIXEL_FORMAT_XRGB32: u32 = freerdp_pixel_format(32, 1, 0, 8, 8, 8);

/// 复刻 FreeRDP 的 `FREERDP_PIXEL_FORMAT` 宏。
///
/// `kind` 取 `FREERDP_PIXEL_FORMAT_TYPE_*`（A=0 / ARGB=1 / ABGR=2 / RGBA=3 / BGRA=4）。
const fn freerdp_pixel_format(bpp: u32, kind: u32, a: u32, r: u32, g: u32, b: u32) -> u32 {
	(bpp << 24) | (kind << 16) | (a << 12) | (r << 8) | (g << 4) | b
}
/// FreeRDP 事件等待的上限。
const MAXIMUM_WAIT_OBJECTS: usize = 64;

/// `WaitForMultipleObjects` 的超时返回码。
const WAIT_TIMEOUT: u32 = 0x0000_0102;

/// 单次 `pump` 最多连打几轮事件。
///
/// 一轮能消化一个「就绪拍」，虚拟通道上就是若干 1600 字节的 SVCC 包。
/// 取 8 是在吞吐和界面新鲜度之间折中：8 轮大约几个毫秒，之后一定要回
/// 上层循环去推帧、收指令，否则拖窗口时画面会一顿一顿的。
const MAX_PUMP_ROUNDS: u32 = 8;

/// 临时清空代理环境变量的 guard。
///
/// FreeRDP 的 `proxy_prepare` 在 `ProxyType == NONE` 时会读
/// `https_proxy`/`HTTPS_PROXY` 环境变量，若存在就把代理改成 HTTP
/// （自动发现 HTTPS 代理）。这会让没配代理的直连 RDP 被本机代理劫持
/// ——S1-6 的 C 程序就是靠 `unset http_proxy https_proxy` 才连通的。
///
/// Daisy 的代理是**显式配置项**（[`RdpProxy`]，经 FreeRDP 内置的
/// SOCKS5/HTTP CONNECT），环境变量里那套自动发现永远不该生效。
/// 因此这里临时清空这些变量，连接建立后由 guard 恢复原值。
struct ProxyEnvGuard {
	saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl ProxyEnvGuard {
	/// 清空所有常见的代理环境变量，记录原值以便恢复。
	fn clear() -> Self {
		const KEYS: &[&str] = &[
			"http_proxy",
			"https_proxy",
			"HTTP_PROXY",
			"HTTPS_PROXY",
			"all_proxy",
			"ALL_PROXY",
			"no_proxy",
			"NO_PROXY",
		];

		let mut saved = Vec::with_capacity(KEYS.len());
		for key in KEYS {
			let old = std::env::var_os(key);
			// SAFETY: 在连接建立前的单线程初始化阶段调用，无并发环境变量访问。
			unsafe { std::env::remove_var(key) };
			saved.push((*key, old));
		}
		Self { saved }
	}
}

impl Drop for ProxyEnvGuard {
	fn drop(&mut self) {
		// 恢复原值（清空前存在过的变量）
		for (key, value) in self.saved.drain(..) {
			// SAFETY: 连接建立后、guard 释放时恢复；本 guard 持有期间无其它线程改环境变量。
			unsafe {
				match value {
					Some(v) => std::env::set_var(key, v),
					None => std::env::remove_var(key),
				}
			}
		}
	}
}

/// context扩展内存里放的东西（`ContextSize` 比 `sizeof(rdpContext)` 多出这么多）。
///
/// 存的都是**指向 Arc 内部数据的裸指针**——Arc 本体由 [`RdpClient`] 持有，
/// 生命周期覆盖整个实例，所以回调期间这些指针始终有效。
struct ClientExt {
	/// 帧、光标等跨线程状态。
	state: *const ClientState,
	/// 剪贴板通道（S8-63）。`enable_clipboard` 之前是空指针。
	clipboard: *const crate::clipboard::Clipboard,
	/// 动态分辨率（S8-64）。`enable_display` 之前是空指针。
	display: *const crate::display::DisplayControl,
	/// 证书指纹校验（S8-65）。`new()` 里就填好，回调随连接发生。
	certificate: *const crate::certificate::CertificateGuard,
	/// 链路读数（带宽）。`new()` 里就填好——带宽测量从连接握手阶段就开始。
	net: *const NetStats,
}

/// 取context 扩展内存的可写引用。
///
/// # Safety
/// `context` 必须是我们创建的、且 `ContextSize` 已按 `sizeof(ClientExt)` 扩展过。
unsafe fn ext_slot_mut(context: *mut ffi::rdpContext) -> &'static mut ClientExt {
	// SAFETY: context 有效，扩展内存已预留。
	unsafe {
		&mut *(context as *mut u8)
			.add(mem::size_of::<ffi::rdpContext>())
			.cast::<ClientExt>()
	}
}

/// 取 context 扩展内存的只读引用。
///
/// # Safety
/// 同 [`ext_slot_mut`]。
unsafe fn ext_slot(context: *mut ffi::rdpContext) -> &'static ClientExt {
	// SAFETY: context 有效，扩展内存已预留。
	unsafe { &*ext_slot_mut(context) }
}

/// 跨线程共享的客户端状态。
///
/// 由 [`RdpClient`] 持有、经 trampoline 传给回调。回调在 FreeRDP 工作线程
/// 执行，读写在原子量 / `Mutex` 上。
struct ClientState {
	/// 最新一帧的像素数据（`stride * height` 字节，XRGB32 内存序）与
	/// 自上次取走以来累积的脏矩形。
	///
	/// 两者放在同一把锁里：`end_paint` 更新画面并并集脏区、`take_frame_update`
	/// 原子地取走脏区，避免「新脏区 + 旧画面」或漏掉更新的竞态。
	frame: std::sync::Mutex<FrameState>,
	/// 帧序号，每次 `EndPaint` 递增。
	///
	/// 界面靠它区分「真有新帧」与「还是上一帧」——一帧 1080p 就是 8 MB，
	/// 每帧无条件克隆 + 重传纹理纯属浪费。
	frame_seq: std::sync::atomic::AtomicU64,
	/// 是否已观察到 `DesktopResize`（分辨率变更）。
	resized: std::sync::atomic::AtomicBool,
	/// 服务端下发的光标位图（已解码成RGBA）。
	///
	/// RDP 不保证把光标合成进画面帧——实测移动指针后服务端一帧新画面都不发。
	/// 所以位图走独立消息（见 `cursor.rs`），界面拿到后自己画。
	cursor: std::sync::Mutex<Option<CursorSprite>>,
	/// 光标序号，变化即代表形状换了。
	cursor_seq: std::sync::atomic::AtomicU64,
	/// 服务端指针缓存：下标 → 位图。
	///
	/// `Pointer Cached Update` **只带一个下标、不带位图**（见
	/// `pointer_cached_trampoline`）。拿不到当初那张图，光标形状就会卡在
	/// 上一次切换的那一个——移出窗口边缘不换回箭头就是踩在这里。
	///
	/// FreeRDP 自带的 `pointer_cache` 本该负责这件事，但它的写入回调在
	/// `PostConnect` 里被我们覆盖了（见 `post_connect_trampoline` 里的
	/// `PointerColor = Some(...)` 等），所以那个缓存永远不会被填充，得自己维护。
	cursor_cache: std::sync::Mutex<std::collections::HashMap<u32, CursorSprite>>,
}

/// 指针缓存最多留多少条。
///
/// 服务端给的 `cacheIndex` 是 `UINT32`，理论上能指向任意下标。不设上限的话，
/// 一个异常服务端就能让缓存无限膨胀——96×96 的 32bpp 光标约 36 KB，
/// 六万多个下标就是 2 GB。
const CURSOR_CACHE_MAX: usize = 256;

/// [`ClientState::frame`] 的锁内状态。
#[derive(Default)]
struct FrameState {
	/// 最新一帧的整屏像素（XRGB32，带 stride）。
	frame: Option<FrameBuffer>,
	/// 自上次 [`RdpClient::take_frame_update`] 起累积的脏矩形。
	///
	/// 只关心包围盒：远端一批更新里改了好几块，合并成一个矩形一次转换/上传。
	dirty: Option<crate::render::PixelRect>,
}

impl ClientState {
	fn new() -> Self {
		Self {
			frame: std::sync::Mutex::new(FrameState::default()),
			frame_seq: std::sync::atomic::AtomicU64::new(0),
			resized: std::sync::atomic::AtomicBool::new(false),
			cursor: std::sync::Mutex::new(None),
			cursor_seq: std::sync::atomic::AtomicU64::new(0),
			cursor_cache: std::sync::Mutex::new(std::collections::HashMap::new()),
		}
	}
}

/// 一帧的像素缓冲。
pub struct FrameBuffer {
	/// 宽度（像素）。
	pub width: u32,
	/// 高度（像素）。
	pub height: u32,
	/// 行宽（字节），不等于 `width * 4`。
	pub stride: u32,
	/// 像素数据，长度 `stride * height`，XRGB32 内存序（X,R,G,B）。
	pub data: Vec<u8>,
}

/// RDP 会话走的代理（显式配置）。
///
/// 经 FreeRDP 内置的 SOCKS5 / HTTP CONNECT 支持实现（`libfreerdp/core/proxy.c`）：
/// FreeRDP 在传输层只拨代理、再向代理请求连接目标主机。代理拨不通时
/// `freerdp_connect` 直接失败，**绝不回退直连**。
#[derive(Clone, PartialEq, Eq)]
pub struct RdpProxy {
	/// 代理类型。
	pub kind: RdpProxyKind,
	/// 代理主机名或 IP（不带 scheme；IPv6 不带方括号）。
	pub host: String,
	/// 代理端口。
	pub port: u16,
	/// 用户名（SOCKS5 用户名/密码认证，RFC 1928；或 HTTP Basic）。
	///
	/// `None` = 匿名连接。配置了用户名却不给密码会被上层拒绝。
	pub username: Option<String>,
	/// 密码。不参与 `Debug`，见下方手写实现。
	pub password: Option<String>,
}

/// [`RdpProxy`] 的类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RdpProxyKind {
	/// SOCKS5 代理。
	Socks5,
	/// HTTP CONNECT 代理。
	Http,
}

impl RdpProxyKind {
	/// 对应 FreeRDP 的 `PROXY_TYPE_*` 值。
	fn free_rdp_type(self) -> u32 {
		match self {
			RdpProxyKind::Socks5 => PROXY_TYPE_SOCKS,
			RdpProxyKind::Http => PROXY_TYPE_HTTP,
		}
	}
}

impl std::fmt::Debug for RdpProxy {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		// 密码绝不进日志；scheme 风格的展示与 daisy-net 的 ProxyEndpoint 一致
		let scheme = match self.kind {
			RdpProxyKind::Socks5 => "socks5",
			RdpProxyKind::Http => "http",
		};
		f.debug_struct(&format!("{scheme}://{}:{}", self.host, self.port))
			.field("username", &self.username)
			.field("password", &self.password.as_ref().map(|_| "<已脱敏>"))
			.finish()
	}
}

/// 连接参数。
///
/// 对应 STEPS.md 步骤 59：host / port / user / password / domain / 分辨率 / 色深。
/// 地址走 [`crate::RdpTarget`]，三种写法（域名 / IPv4 / IPv6）都支持。
#[derive(Clone)]
pub struct ConnectionParams {
	/// 主机名或 IP（IPv6 不带方括号，交给 `FreeRDP_ServerHostname`）。
	pub host: String,
	/// 端口，默认 3389。
	pub port: u16,
	/// 用户名。
	pub user: String,
	/// 密码。不参与 `Debug`，见下方手写实现。
	pub password: String,
	/// 域名（通常为空）。
	pub domain: String,
	/// 桌面宽度（像素）。
	pub width: u32,
	/// 桌面高度（像素）。
	pub height: u32,
	/// 是否映射剪贴板。
	///
	/// 对应 mstsc 连接前的「剪贴板」勾选项。为 false 时连 `cliprdr`
	/// 通道都不安装——不装就不会有协议往返，比装了再忽略更干净。
	pub clipboard: bool,
	/// 远端会话 DPI 缩放百分比（100 = 不缩放；200 = Retina 上让远端按 200% 渲染）。
	///
	/// 写进 GCC 的 `desktopScaleFactor`；`deviceScaleFactor` 由
	/// [`crate::display::device_scale_factor`] 推导（只能是 100/140/180）。
	/// 只有「自动（适应本机 DPI）」模式在 Retina 上才填 200。
	pub dpi_scale: u32,
	/// 代理（显式配置）。`None` = 直连。
	///
	/// 配了代理就**只**走代理：FreeRDP 传输层只拨代理，代理拨不通时
	/// 连接失败并报错，没有任何直连回退。
	pub proxy: Option<RdpProxy>,
}

impl ConnectionParams {
	/// 最简构造：只给主机、用户、密码，其余用默认值。
	#[must_use]
	pub fn new(
		host: impl Into<String>,
		user: impl Into<String>,
		password: impl Into<String>,
	) -> Self {
		Self {
			host: host.into(),
			port: crate::DEFAULT_RDP_PORT,
			user: user.into(),
			password: password.into(),
			domain: String::new(),
			width: 1024,
			height: 768,
			// 剪贴板默认开：远程桌面的主要用途就是跨机搬文本
			clipboard: true,
			dpi_scale: 100,
			proxy: None,
		}
	}

	/// 是否映射剪贴板（对应 mstsc 连接前的勾选项）。
	#[must_use]
	pub fn with_clipboard(mut self, clipboard: bool) -> Self {
		self.clipboard = clipboard;
		self
	}

	/// 指定远端 DPI 缩放百分比（100–500）。
	#[must_use]
	pub fn with_dpi_scale(mut self, dpi_scale: u32) -> Self {
		self.dpi_scale = dpi_scale;
		self
	}

	/// 指定端口。
	#[must_use]
	pub fn with_port(mut self, port: u16) -> Self {
		self.port = port;
		self
	}

	/// 指定分辨率。
	#[must_use]
	pub fn with_resolution(mut self, width: u32, height: u32) -> Self {
		self.width = width;
		self.height = height;
		self
	}

	/// 指定代理。配了就**只**走代理，代理拨不通时连接失败（无直连回退）。
	#[must_use]
	pub fn with_proxy(mut self, proxy: RdpProxy) -> Self {
		self.proxy = Some(proxy);
		self
	}
}

impl std::fmt::Debug for ConnectionParams {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		// 密码绝不进日志
		f.debug_struct("ConnectionParams")
			.field("host", &self.host)
			.field("port", &self.port)
			.field("user", &self.user)
			.field("domain", &self.domain)
			.field("width", &self.width)
			.field("height", &self.height)
			.field("dpi_scale", &self.dpi_scale)
			.field("proxy", &self.proxy)
			.field("password", &"<已脱敏>")
			.finish()
	}
}

/// 一个 FreeRDP 客户端实例的 RAII 封装。
pub struct RdpClient {
	instance: *mut ffi::freerdp,
	state: Arc<ClientState>,
	connected: bool,
	/// 剪贴板通道（S8-63）。由外部注入（见 [`RdpClient::use_clipboard`]），
	/// 不注入则 `connect` 时自建。
	clipboard: Option<Arc<crate::clipboard::Clipboard>>,
	/// 最近一次的连接参数（决定要不要装剪贴板通道）。
	///
	/// `connect` 之前 `enable_clipboard` 就要用到，所以得单独记一份——
	/// 参数本身是 `connect` 的入参，那时还没存进结构体。
	connect_params: Option<ConnectionParams>,
	/// 剪贴板回调是否已经接管。
	///
	/// 通道要等握手之后才打开，所以接管必然晚于 `connect`——这个标记
	/// 让我们只尝试一次，不用每帧都去查通道表。
	clipboard_bound: std::sync::atomic::AtomicBool,
	/// 动态分辨率（S8-64）。只保留一份 `Arc`，指针通过扩展内存给回调。
	display: Option<Arc<crate::display::DisplayControl>>,
	/// 证书指纹校验（S8-65）。连接前写入期望值，连接后取观察结果。
	certificate: Arc<crate::certificate::CertificateGuard>,
	/// 链路实测读数（带宽）。与界面共享一份：收包线程写、界面每帧读。
	net: Arc<NetStats>,
}

// `*mut freerdp` 跨线程移动需要显式声明 Send。
unsafe impl Send for RdpClient {}

/// cliprdr 客户端的日志 tag。
///
/// **这个字符串不能猜。** FreeRDP 里是
/// `CHANNELS_TAG("cliprdr.client")`（`cliprdr_main.c` 的 `VirtualChannelEntryEx`
/// 与 `cliprdr_process_*` 都用它取 logger），而两个宏是：
/// ```c
/// #define FREERDP_TAG(tag) "com.freerdp." tag
/// #define CHANNELS_TAG(tag) FREERDP_TAG("channels.") tag   // include/freerdp/channels/log.h
/// ```
/// 展开后是 **`com.freerdp.channels.cliprdr.client`**——
/// 中间的 `channels.` 极易漏掉。写错时 `WLog_Get` **不报错**，
/// 只是新建一个没人写的 logger，于是日志文件生成却是 0 字节，
/// 看起来像「没消息」，实际是「写错了地方」。
const CLIPRDR_CLIENT_LOG_TAG: &std::ffi::CStr = c"com.freerdp.channels.cliprdr.client";

/// 是否要打 FreeRDP 协议层日志。
///
/// **默认关**：那是排查通道问题的手术刀，不是日常运行的一部分。
/// 光剪贴板一个通道，一次粘贴就有十几条 DEBUG；常开既占磁盘，
/// 也让人看不见真正该看的应用日志。
///
/// 需要时 `DAISY_FREERDP_LOG=1 daisy-app` 启动，
/// 日志落到 `$TMPDIR/daisy-freerdp-cliprdr.log`（落脚点由应用层设）。
pub fn protocol_log_enabled() -> bool {
	parse_switch(std::env::var("DAISY_FREERDP_LOG").ok().as_deref())
}

/// 环境变量开关的取值规则：**只有明确表示「开」才开**。
///
/// 未设 / 空串 / `0` / `off` / `false` / `no` 一律算关——
/// 一个打错的变量名不该顺手打开一堆 DEBUG 日志。
fn parse_switch(value: Option<&str>) -> bool {
	let Some(raw) = value else {
		return false;
	};
	!matches!(
		raw.trim().to_ascii_lowercase().as_str(),
		"" | "0" | "off" | "false" | "no"
	)
}

/// 只把 cliprdr 客户端这一个 tag 的日志级别开到 DEBUG。
///
/// **落盘路径不在这里设**：FreeRDP 的根 logger 只初始化一次，
/// 由首次 `WLog_Get`（发生在 `freerdp_new()` 内部）触发，
/// 任何「连接前」的调用都太晚——必须由应用层在 `main` 开头设好
/// `WLOG_APPENDER` / `WLOG_FILEAPPENDER_OUTPUT_FILE_PATH`。
///
/// 一条会话的链路实测读数：服务端带宽测量窗口的累计 `(总字节, 总毫秒)`。
///
/// Windows 会持续发起测量窗口（`BW_START` → 数据 → `BW_STOP`），每个窗口只
/// 有几毫秒、一两千字节，单独算出来抖得厉害；累加后才稳定。用原子量是为了
/// 让回调不加锁——它跑在收包线程里。
///
/// **必须按会话各持一份**（而不是一个进程级静态量）：两个 RDP 标签页同时
/// 开着时，`connect` 里的清零会把对方的样本一起抹掉，读数还会互相串。
#[derive(Debug, Default)]
pub struct NetStats {
	/// 累计字节数。
	bytes: AtomicU64,
	/// 累计毫秒数（测量窗口的时长之和）。
	millis: AtomicU64,
}

impl NetStats {
	/// 记一个测量窗口。
	fn add_window(&self, bytes: u32, millis: u32) {
		if millis == 0 || bytes == 0 {
			return;
		}
		self.bytes.fetch_add(u64::from(bytes), Ordering::Relaxed);
		self.millis.fetch_add(u64::from(millis), Ordering::Relaxed);
	}

	/// 清空累计量。新会话开始前调，避免上个会话的样本串进来。
	pub fn reset(&self) {
		self.bytes.store(0, Ordering::Relaxed);
		self.millis.store(0, Ordering::Relaxed);
	}

	/// 累计平均带宽（kbps）。`None` 表示还没有任何样本。
	///
	/// 是**实测值**（服务端发起窗口、我们统计窗口内收到的字节），
	/// 比任何估算都准；缺点是只在服务端主动测量时才有样本
	/// （Windows 主机在会话期内一直在测，xrdp 一类则完全不测）。
	pub fn kbps(&self) -> Option<u64> {
		let millis = self.millis.load(Ordering::Relaxed);
		if millis == 0 {
			return None;
		}
		Some(self.bytes.load(Ordering::Relaxed) * 8 / millis)
	}
}

/// 服务端测完一个带宽窗口后的**纯观察**回调。
///
/// FreeRDP 在 `autodetect_recv_bandwidth_measure_stop` 里先把 `Bandwidth
/// Measure Results` 发回服务端，**再**调这个回调——所以覆盖它不影响协议，
/// 只是旁听。默认值是空指针（日志里 `IFCALLRET(...) == nullptr`）。
///
/// 回调只拿到 `rdpAutoDetect*`，累加目标从它的 `context` 扩展内存里取
/// （[`ClientExt::net`]）——这样两个会话各记各的。
unsafe extern "C" fn on_bandwidth_measure_result(
	autodetect: *mut ffi::rdpAutoDetect,
	_: ffi::RDP_TRANSPORT_TYPE,
	_: ffi::UINT16,
	_: ffi::UINT16,
	time_delta: ffi::UINT32,
	byte_count: ffi::UINT32,
) -> ffi::BOOL {
	if time_delta > 0 && byte_count > 0 && !autodetect.is_null() {
		// SAFETY: 回调由 FreeRDP 在 context 存活期间调用；context 是我们
		// 自己创建的、扩展内存已按 ClientExt 预留，其中 `net` 指向
		// `RdpClient` 持有的 Arc（生命周期覆盖整个实例）。
		unsafe {
			let context = (*autodetect).context;
			if !context.is_null() {
				let net = ext_slot(context).net;
				if !net.is_null() {
					(*net).add_window(byte_count, time_delta);
				}
			}
		}
	}
	1
}

/// 协议日志要打开的 `(tag, 级别)` 对。
///
/// 只开需要的几个：整个 FreeRDP 的 DEBUG 里画面/键盘每秒几百条，会把真正
/// 有用的报文淹掉。剪贴板用 DEBUG（逐条报文）；autodetect 用 TRACE——RTT 与
/// 带宽测量的报文都在那一级，是判断「服务端到底测没测」的唯一依据。
const PROTOCOL_LOG_TAGS: &[(&std::ffi::CStr, &std::ffi::CStr)] = &[
	(CLIPRDR_CLIENT_LOG_TAG, c"DEBUG"),
	(c"com.freerdp.core.autodetect", c"TRACE"),
];

fn enable_freerdp_protocol_log() {
	if !protocol_log_enabled() {
		return;
	}
	// SAFETY: WLog_Get 按名字取/建 logger，返回的句柄由 FreeRDP 自己持有，
	// 这里只设级别，不接管生命周期。
	for (tag, level) in PROTOCOL_LOG_TAGS {
		unsafe {
			let log = ffi::WLog_Get(tag.as_ptr());
			if log.is_null() {
				tracing::warn!("取 FreeRDP logger 失败：{}", tag.to_string_lossy());
				continue;
			}
			if ffi::WLog_SetStringLogLevel(log, level.as_ptr()) == 0 {
				tracing::warn!("打开 FreeRDP 协议日志失败：{}", tag.to_string_lossy());
			}
		}
	}
	tracing::info!(
		"已打开 FreeRDP 协议日志：{}",
		PROTOCOL_LOG_TAGS
			.iter()
			.map(|(tag, level)| format!("{}={}", tag.to_string_lossy(), level.to_string_lossy()))
			.collect::<Vec<_>>()
			.join(", ")
	);
}

/// Windows 上先初始化 WinSock——**这是 FreeRDP 库的使用者义务**。
///
/// FreeRDP 的库里没有任何一处 `WSAStartup`，它只在自带的示例客户端
/// （`client/Windows/wf_client.c`）里调。没初始化时 `getaddrinfo` 直接失败，
/// 现象极具误导性：连 `127.0.0.1` 这种字面量都会被判成
/// `ERRCONNECT_DNS_NAME_NOT_FOUND`，看着像域名解析坏了。
///
/// 只在 Windows 下存在；macOS 的 socket 不需要初始化。
#[cfg(windows)]
fn ensure_winsock() -> Result<()> {
	use std::sync::Once;
	use std::sync::atomic::{AtomicI32, Ordering};
	use windows_sys::Win32::Networking::WinSock::{WSADATA, WSAStartup};

	// 进程内只做一次：WSAStartup 是引用计数的，反复调用虽不致命，
	// 但把结果缓存下来才能保证「第一次失败」被稳定报出来。
	static ONCE: Once = Once::new();
	static CODE: AtomicI32 = AtomicI32::new(0);

	ONCE.call_once(|| {
		let mut data: WSADATA = unsafe { std::mem::zeroed() };
		// SAFETY: WSADATA 是 POD 结构，WSAStartup 只往里写。
		let code = unsafe { WSAStartup(0x0202, &mut data) };
		CODE.store(code, Ordering::Release);
	});

	match CODE.load(Ordering::Acquire) {
		0 => Ok(()),
		code => Err(RdpError::Platform(format!(
			"WSAStartup 失败（错误码 {code}），系统网络栈不可用"
		))),
	}
}

#[cfg(not(windows))]
fn ensure_winsock() -> Result<()> {
	Ok(())
}

/// 输入唤醒事件：给会话线程的 `pump` 一个「有输入到了」的可等待句柄。
///
/// 会话线程平时阻塞在 `WaitForMultipleObjects` 上只等 FreeRDP 的网络句柄，
/// UI 把输入塞进命令队列时它并不知情——只能等 30ms 超时或下一包网络数据，
/// 鼠标移动因此被压成一簇一簇的。这里用 WinPR 的跨平台事件（macOS 是
/// pipe/eventfd、Windows 是内核事件），把它和 FreeRDP 的句柄一起等：
/// UI 侧入队后 `wake()`，会话线程立刻醒来消费队列。
///
/// 手动复位（manual reset = 1）：等方在 pump 里看到它后显式 `reset()`。
/// WinPR 在 Unix 上**没有实现自动复位事件**（`CreateEventA` 会直接报
/// `auto-reset events not yet implemented` 并建出个手动复位事件），所以
/// 不能依赖自动复位——统一手动复位，两个平台行为一致。
pub struct InputWaker {
	handle: ffi::HANDLE,
}

// 事件句柄本身可跨线程安全使用（SetEvent 与 WaitFor* 并发是 Win32/WinPR 的契约）。
unsafe impl Send for InputWaker {}
unsafe impl Sync for InputWaker {}

impl InputWaker {
	/// 创建一个未触发（未唤醒）的手动复位事件。
	///
	/// 失败时调用方应按「没有唤醒」降级（退化为旧的定时等待），不要因此
	/// 拒绝建立会话。
	pub fn new() -> Result<Self> {
		// SAFETY: 无名称、默认安全属性；manualReset=1、初始无信号。
		let handle = unsafe { ffi::CreateEventA(ptr::null_mut(), 1, 0, ptr::null()) };
		if handle.is_null() {
			return Err(RdpError::Platform("创建输入唤醒事件失败".to_string()));
		}
		Ok(Self { handle })
	}

	/// 唤醒正在等待的会话线程（可在任意线程调用）。
	pub fn wake(&self) {
		// SAFETY: handle 由 Self 持有且有效。
		unsafe {
			ffi::SetEvent(self.handle);
		}
	}

	/// 复位事件（只由等待方在消费掉唤醒信号后调用）。
	///
	/// 复位必须发生在外层 drain 命令队列之前：从「等返回」到「复位」之间
	/// 新来的 `wake()` 虽然会被这次复位吞掉信号，但它的指令已经在队列里，
	/// 紧接着的 drain 会一并消费，不会丢。
	fn reset(&self) {
		// SAFETY: handle 由 Self 持有且有效。
		unsafe {
			ffi::ResetEvent(self.handle);
		}
	}

	/// 原始句柄，供 `pump_with_wake` 拼进等待集合。
	fn raw(&self) -> ffi::HANDLE {
		self.handle
	}
}

impl Drop for InputWaker {
	fn drop(&mut self) {
		// SAFETY: handle 由 Self 独占持有；释放前不会再有等待者使用它——
		// 会话线程持有自己的 Arc，最后一个持有者析构时等待早已结束。
		unsafe {
			ffi::CloseHandle(self.handle);
		}
	}
}

impl RdpClient {
	/// 创建实例与 context。
	///
	/// 这一步只做分配与回调挂载，不建立网络连接。
	pub fn new() -> Result<Self> {
		ensure_winsock()?;

		// SAFETY: freerdp_new 无前置条件，返回新实例或 NULL。
		let instance = unsafe { ffi::freerdp_new() };
		if instance.is_null() {
			return Err(RdpError::Gdi("freerdp_new 失败".to_string()));
		}

		let state = Arc::new(ClientState::new());

		// 扩展 ContextSize：多出的空间放一个 [`ClientExt`]。
		// 注意这里存的是「指向 Arc 内部数据的裸指针」——Arc 本体由 RdpClient
		// 持有，生命周期覆盖整个实例，因此回调期间指针始终有效。
		let certificate = Arc::new(crate::certificate::CertificateGuard::new());
		let net = Arc::new(NetStats::default());
		let ext = ClientExt {
			state: Arc::as_ptr(&state),
			// 剪贴板 / 动态分辨率都要等对应的 `enable_*` 才建好（`connect` 之前），
			// 这里先留空，由那次调用填。
			clipboard: std::ptr::null(),
			display: std::ptr::null(),
			// 证书校验必须**连接之前**就位：握手一开始就会问
			certificate: Arc::as_ptr(&certificate),
			net: Arc::as_ptr(&net),
		};
		let context_size = mem::size_of::<ffi::rdpContext>() + mem::size_of::<ClientExt>();

		// SAFETY: instance 非空，写字段是 FreeRDP 的既有约定。
		unsafe {
			(*instance).ContextSize = context_size;
			(*instance).ContextNew = Some(context_new_trampoline);
			// 证书校验：**不注册这两个回调就等于不校验**（见 `certificate` 模块说明）
			(*instance).VerifyCertificateEx = Some(verify_certificate_trampoline);
			(*instance).VerifyChangedCertificateEx = Some(verify_changed_certificate_trampoline);
		}

		// SAFETY: instance 非空且 ContextSize 已设。
		let ok = unsafe { ffi::freerdp_context_new(instance) };
		if ok == 0 {
			// 失败也要释放实例，避免泄漏
			// SAFETY: instance 有效。
			unsafe { ffi::freerdp_free(instance) };
			return Err(RdpError::Gdi("freerdp_context_new 失败".to_string()));
		}

		// 把扩展数据写进 context 扩展内存。
		// SAFETY: context 非空，扩展内存已由 ContextSize 预留。
		unsafe {
			*ext_slot_mut((*instance).context) = ext;
			// GFX 通道不依赖剪贴板 / 动态分辨率开关，钩子必须在**这里**就挂上：
			// `freerdp_connect` 会重建 channels 再调 LoadChannels，GFX 走不了
			// `enable_*` 那条路（那是可选能力的挂法）。
			(*instance).LoadChannels = Some(load_channels_trampoline);
		}

		Ok(Self {
			instance,
			state,
			connected: false,
			clipboard: None,
			clipboard_bound: std::sync::atomic::AtomicBool::new(false),
			display: None,
			certificate,
			net,
			connect_params: None,
		})
	}

	/// 与界面共享的链路读数句柄。
	///
	/// 界面线程持着它每帧读 `kbps`，收包线程在带宽回调里累加——都走原子量，
	/// 不需要锁。
	#[must_use]
	pub fn net_stats(&self) -> Arc<NetStats> {
		Arc::clone(&self.net)
	}

	/// 连接前告知「这台机器以前记录的证书指纹」。
	///
	/// 传 `None` 表示库里没有记录——首次连接，判定为
	/// [`crate::certificate::Verdict::FirstSight`]，连上后由上层写库。
	///
	/// **必须在 `connect` 之前调用**：握手一开始就会问证书。
	pub fn trust_certificate(&self, fingerprint: Option<&str>) {
		self.certificate.trust(fingerprint);
	}

	/// 连接之后取走证书观察结果（首连 / 一致 / 变更）。
	///
	/// 取一次就清空：调用方拿到之后要么写库、要么据此报错，不该反复读。
	#[must_use]
	pub fn certificate_observation(&self) -> Option<crate::certificate::Observation> {
		self.certificate.take()
	}

	/// 写连接参数并建立连接。
	///
	/// `params.password` 只在写入 settings 期间短暂存在，函数返回后
	/// 本地 CString 立即释放（密码不复用）。
	pub fn connect(&mut self, params: &ConnectionParams) -> Result<()> {
		// GCC 的 `desktopScaleFactor` / `deviceScaleFactor` 决定**新会话的 DPI**。
		//
		// 关键在 `deviceScaleFactor` 只能取 100 / 140 / 180：规范规定两个
		// 字段任一非法时整组缩放都会被服务端忽略。以前把两者填成同一个值
		//（例如 150/150、200/200）实测「怎么都不生效」，据此得出的「远端
		// DPI 驱动不了」结论是错的。2026-12-27 在 korialuo-dev（Win10
		// 19044）复测：`200/180`、`200/140`、`200/100` 都让会话真的进入
		// 200%（任务栏 40→80px，新登录与重连均生效）；`200/200` 与
		// `150/140` 仍退回 100%。因此这里用 `dpi_scale` + 合法设备因子下发。
		//
		// 默认仍是 100（固定分辨率、兼容模式），只有「自动（适应本机 DPI）」
		// 模式在 Retina 上才用 200，见 `rdp_view::desired_remote_dpi`。
		// 物理尺寸填原始 96DPI 折算值即可（与 0/0 同样生效，实测无影响）。
		let dpi_scale = params.dpi_scale.clamp(100, 500);
		// 存一份给 `enable_clipboard` 用（它必须在 connect 之前调用）
		self.connect_params = Some(params.clone());

		// FreeRDP 的 proxy_prepare 在 ProxyType == NONE 时会读
		// https_proxy/HTTPS_PROXY 环境变量自动发现代理，把直连劫持成走代理。
		// Daisy 的代理是显式配置项（写入 settings，见下面的 proxy 段），
		// 环境变量那套自动发现绝不该生效，因此连接期间临时清空。
		let _proxy_guard = ProxyEnvGuard::clear();

		// SAFETY: instance/context 有效。
		let settings = unsafe { (*self.instance).context.as_ref() }.map(|c| c.settings);
		let Some(settings) = settings else {
			return Err(RdpError::InvalidParams("settings 为空".to_string()));
		};

		// 用 CString 保证 NUL 结尾，避免 set_string 读越界。
		let host_c = std::ffi::CString::new(params.host.as_str())
			.map_err(|_| RdpError::InvalidParams("主机名含 NUL 字节".to_string()))?;
		let user_c = std::ffi::CString::new(params.user.as_str())
			.map_err(|_| RdpError::InvalidParams("用户名含 NUL 字节".to_string()))?;
		let pass_c = std::ffi::CString::new(params.password.as_str())
			.map_err(|_| RdpError::InvalidParams("密码含 NUL 字节".to_string()))?;
		let domain_c = std::ffi::CString::new(params.domain.as_str())
			.map_err(|_| RdpError::InvalidParams("域名含 NUL 字节".to_string()))?;

		// SAFETY: settings 非空，各 CString 有效。
		let ok = unsafe {
			ffi::freerdp_settings_set_string(
				settings,
				ffi::FreeRDP_Settings_Keys_String::FreeRDP_ServerHostname,
				host_c.as_ptr(),
			) != 0 && ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_ServerPort,
				u32::from(params.port),
			) != 0 && ffi::freerdp_settings_set_string(
				settings,
				ffi::FreeRDP_Settings_Keys_String::FreeRDP_Username,
				user_c.as_ptr(),
			) != 0 && ffi::freerdp_settings_set_string(
				settings,
				ffi::FreeRDP_Settings_Keys_String::FreeRDP_Password,
				pass_c.as_ptr(),
			) != 0 && ffi::freerdp_settings_set_string(
				settings,
				ffi::FreeRDP_Settings_Keys_String::FreeRDP_Domain,
				domain_c.as_ptr(),
			) != 0 && ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopWidth,
				params.width,
			) != 0 && ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopHeight,
				params.height,
			) != 0
			// 远端 DPI 缩放：DeviceScaleFactor 必须由 device_scale_factor 推导
			//（只能是 100/140/180），不能与 DesktopScaleFactor 填同一个值。
			&& ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopScaleFactor,
				dpi_scale,
			) != 0 && ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DeviceScaleFactor,
				crate::display::device_scale_factor(dpi_scale),
			) != 0 && ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopPhysicalWidth,
				physical_mm(params.width),
			) != 0 && ffi::freerdp_settings_set_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopPhysicalHeight,
				physical_mm(params.height),
		) != 0 && ffi::freerdp_settings_set_uint32(
			settings,
			ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_ColorDepth,
			32,
		) != 0 && ffi::freerdp_settings_set_bool(
			settings,
			ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_SoftwareGdi,
			1,
		) != 0
			// 网络特征检测：Daisy 没调 `freerdp_settings_set_default_order_support`，
			// 这一项默认是 FALSE，等于把整个 connect-time autodetect 阶段跳过——
			// 服务端不会测 RTT/带宽，`autodetect` 里的读数恒为 0。
			// 打开后客户端会在连接时发一次 RTT 请求（多几百字节），换取链路质量读数。
			&& ffi::freerdp_settings_set_bool(
				settings,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_NetworkAutoDetect,
				1,
			) != 0 && ffi::freerdp_settings_set_bool(
				settings,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_Authentication,
				1,
			) != 0 && ffi::freerdp_settings_set_bool(
				settings,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_NlaSecurity,
				1,
			) != 0 && ffi::freerdp_settings_set_bool(
				settings,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_TlsSecurity,
				1,
			) != 0 && ffi::freerdp_settings_set_bool(
				settings,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_RdpSecurity,
				1,
			) != 0
		};

		if !ok {
			return Err(RdpError::InvalidParams("写入连接参数失败".to_string()));
		}

		// 代理（显式配置）：走 FreeRDP 内置的 SOCKS5 / HTTP CONNECT
		// （`transport.c::transport_connect` → `proxy_prepare`/`proxy_connect`）。
		// 设了代理后传输层**只拨代理**，代理拨不通时 `freerdp_connect` 直接
		// 失败——绝无直连回退（Daisy 的约定：走不通就报错）。
		// 没配代理则显式关掉（NONE）：`proxy_prepare` 在 NONE 时还会读
		// https_proxy 环境变量自动发现代理，`ProxyEnvGuard` 负责清掉它们，
		// 两者一起保证「没配代理 = 纯直连」。
		// SAFETY: settings 非空；下面各 CString 在调用期间有效。
		let proxy_ok = match params.proxy.as_ref() {
			Some(proxy) => {
				let host_c = std::ffi::CString::new(proxy.host.as_str())
					.map_err(|_| RdpError::InvalidParams("代理地址含 NUL 字节".to_string()))?;
				// FreeRDP 的用户名/密码传 NULL 表示匿名；传空串会被当成
				// 空凭据参与认证，语义不同，所以 None 时必须显式置 NULL。
				let user_c = match &proxy.username {
					Some(username) => {
						Some(std::ffi::CString::new(username.as_str()).map_err(|_| {
							RdpError::InvalidParams("代理用户名含 NUL 字节".to_string())
						})?)
					},
					None => None,
				};
				let pass_c = match &proxy.password {
					Some(password) => {
						Some(std::ffi::CString::new(password.as_str()).map_err(|_| {
							RdpError::InvalidParams("代理密码含 NUL 字节".to_string())
						})?)
					},
					None => None,
				};
				let user_ptr = user_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
				let pass_ptr = pass_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
				unsafe {
					ffi::freerdp_settings_set_uint32(
						settings,
						ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_ProxyType,
						proxy.kind.free_rdp_type(),
					) != 0 && ffi::freerdp_settings_set_string(
						settings,
						ffi::FreeRDP_Settings_Keys_String::FreeRDP_ProxyHostname,
						host_c.as_ptr(),
					) != 0 && ffi::freerdp_settings_set_uint16(
						settings,
						ffi::FreeRDP_Settings_Keys_UInt16::FreeRDP_ProxyPort,
						proxy.port,
					) != 0 && ffi::freerdp_settings_set_string(
						settings,
						ffi::FreeRDP_Settings_Keys_String::FreeRDP_ProxyUsername,
						user_ptr,
					) != 0 && ffi::freerdp_settings_set_string(
						settings,
						ffi::FreeRDP_Settings_Keys_String::FreeRDP_ProxyPassword,
						pass_ptr,
					) != 0
				}
			},
			None => unsafe {
				ffi::freerdp_settings_set_uint32(
					settings,
					ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_ProxyType,
					PROXY_TYPE_NONE,
				) != 0
			},
		};
		if !proxy_ok {
			return Err(RdpError::InvalidParams("写入代理配置失败".to_string()));
		}

		// SAFETY: instance 有效，settings 已写入。
		// 挂带宽观察回调：必须在 autodetect 收到第一个 PDU 之前，所以紧贴在
		// `freerdp_connect` 前面。先清零累计量，避免上一会话的样本串进来。
		// SAFETY: instance/context 有效，autodetect 由 FreeRDP 持有。
		{
			self.net.reset();
			unsafe {
				let context = (*self.instance).context;
				if !context.is_null() {
					let autodetect = (*context).autodetect;
					if !autodetect.is_null() {
						(*autodetect).ClientBandwidthMeasureResult =
							Some(on_bandwidth_measure_result);
					}
				}
			}
		}

		// 通道连接事件的接管已移到 connect 成功之后（见下方 bind_channel_events）：
		// 必须等 core 在 freerdp_connect 内部把 drdynvc 的 OnChannelConnected
		// 挂好（client.c:549-559）才能覆盖它；而 disp / rdpgfx 的连接事件只
		// 会发生在此后的 pump 里（服务端 DVC create 响应先于此到达不了），
		// 所以「connect 返回后、第一轮 pump 前」绑定不漏任何事件。
		// 不走 PubSub 订阅的原因见 display.rs 模块文档（MSVC ARM64 variadic）。
		//
		// 本次连接开始前清掉上一场的绑定锁存（PostDisconnect 也会清；
		// 这里兜底连接失败不走 PostDisconnect 的情形）——否则重连时
		// 新的 drdynvc 上下文不会被接管。
		crate::display::reset_channel_binding();

		let connected = unsafe { ffi::freerdp_connect(self.instance) };
		if connected == 0 {
			// 证书被拒时 FreeRDP 只会报一句泛泛的连接错误码，真正的原因在我们这边：
			// 取一次观察结果，把「记录的是 X、这次是 Y」说清楚
			if let Some(observation) = self.certificate.take()
				&& let crate::certificate::Verdict::Changed { expected } = &observation.verdict
			{
				return Err(RdpError::Certificate {
					reason: format!(
						"服务端证书与记录不符——记录为 {}，本次为 {}。可能是重装过系统，\
						 也可能有人在冒充这台机器；确认无误后可先删除该主机的证书记录再连。",
						crate::certificate::format_fingerprint(expected),
						crate::certificate::format_fingerprint(&observation.fingerprint),
					),
				});
			}

			// SAFETY: context 有效。
			let code = unsafe { ffi::freerdp_get_last_error((*self.instance).context) };
			let message = unsafe { ffi::freerdp_get_last_error_string(code) };
			let message = if message.is_null() {
				"未知错误".to_string()
			} else {
				// SAFETY: freerdp_get_last_error_string 返回静态字符串。
				unsafe { std::ffi::CStr::from_ptr(message) }
					.to_string_lossy()
					.into_owned()
			};
			let error = Self::classify_connect_error(code, message);
			// 走代理时点明「败在哪一段」：TCP 阶段失败最常见的原因就是
			// 代理软件没开 / 端口不对。没有直连回退，必须把话说清楚。
			return Err(match (params.proxy.as_ref(), error) {
				(Some(proxy), RdpError::Connect { code, message }) => RdpError::Connect {
					code,
					message: format!(
						"经代理 {}:{} 连接失败（代理软件在运行、端口正确吗？）——\n{}",
						proxy.host, proxy.port, message
					),
				},
				(_, error) => error,
			});
		}

		// connect 成功后的第一件事：接管 drdynvc 的「通道已连接」回调。
		// 此刻第一轮 pump 还没跑，disp / rdpgfx 无论多快连接都不会错过。
		// （绑不上只可能是 drdynvc 没装上——那是配置问题，pump 里会再试。）
		// SAFETY: instance 有效，且只在会话线程调用。
		unsafe { crate::display::bind_channel_events(&mut *self.instance) };

		self.connected = true;
		Ok(())
	}

	/// 注入外部剪贴板（S8-63）。
	///
	/// **必须在 `connect` 之前调**：通道装载时要把回调接到这个实例上，
	/// 界面之后读写的也必须是同一个。不注入的话 `connect` 会自建一个，
	/// 界面写的内容就到不了真正装着回调的那一个上。
	pub fn use_clipboard(&mut self, clipboard: std::sync::Arc<crate::clipboard::Clipboard>) {
		self.clipboard = Some(clipboard);
	}

	/// 启用剪贴板通道（S8-63）。**必须在 [`Self::connect`] 之前调。**
	///
	/// **为什么不能连接之后再装**：`freerdp_connect` 内部会调
	/// `utils_reload_channels`（`libfreerdp/core/utils.c:574`），它**free 掉整个
	/// `context->channels` 再重建**，然后调 `instance->LoadChannels` 钩子。
	/// 通道必须在这个钩子里装——连接完成后手动装会拿到
	/// `CHANNEL_RC_ALREADY_CONNECTED`（实测报的正是这个错误）。
	///
	/// 没注入剪贴板就自建一个，库单独用（如探针）时也能有剪贴板。
	pub fn enable_clipboard(&mut self) {
		// 用户关掉了映射（对应 mstsc 那个勾选项）：连通道都不装。
		// 不装的好处是完全没有协议往返，也不必再维护"装了但不用"的状态。
		if self.connect_params.as_ref().is_some_and(|p| !p.clipboard) {
			tracing::debug!("剪贴板映射已关闭，不安装 cliprdr 通道");
			return;
		}
		let clipboard = self
			.clipboard
			.clone()
			.unwrap_or_else(|| std::sync::Arc::new(crate::clipboard::Clipboard::new()));
		// SAFETY: instance 有效；扩展内存已按 ClientExt 预留；Arc 由 self 持有。
		unsafe {
			let context = (*self.instance).context;
			if !context.is_null() {
				ext_slot_mut(context).clipboard = Arc::as_ptr(&clipboard);
				// **必须在 connect 之前宣告「我要剪贴板重定向」**。
				// `RedirectClipboard` 进的是 GCC 能力协商报文——服务端据此
				// 决定要不要给我们发剪贴板。不宣告的话通道能开、能握手、
				// 能发格式列表（服务端还回 OK），但**永远不来索要数据**。
				// 症状极隐蔽：一切看起来正常，只有内容送不过去。
				let settings = (*context).settings;
				if !settings.is_null() {
					ffi::freerdp_settings_set_bool(
						settings,
						ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_RedirectClipboard,
						1,
					);
				}
				// **必须显式开剪贴板功能位**。`ClipboardFeatureMask` 默认是 0，
				// 而 FreeRDP 在 cliprdr 的 8 处（`cliprdr_main.c` / `cliprdr_format.c`）
				// 都要读它来决定放不放行——为 0 就一路丢弃，
				// 表现是「通道握手正常、回调都进得去，但收发全无动静」。
				// 不设的话第一版就是这样：协议跑通，界面一点反应都没有。
				let settings = (*context).settings;
				if !settings.is_null() {
					ffi::freerdp_settings_set_uint32(
						settings,
						ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_ClipboardFeatureMask,
						crate::clipboard::FEATURE_MASK_ALL,
					);
				}
			}
			(*self.instance).LoadChannels = Some(load_channels_trampoline);
		}
		// 日志的落盘路径由应用层在 main 开头设好（早于任何 FreeRDP 调用），
		// 这里只负责把 cliprdr 这个 tag 的级别开到 DEBUG。
		enable_freerdp_protocol_log();
		self.clipboard = Some(clipboard);
	}

	/// 启用动态分辨率（S8-64）。**必须在 [`Self::connect`] 之前调。**
	///
	/// 和剪贴板同理：`freerdp_connect` 会重建 `context->channels`，
	/// 真正的通道加载必须发生在 `LoadChannels` 钩子里（见 [`load_channels_trampoline`]）。
	/// 这里只做两件事：把实例挂进扩展内存、确保钩子已装上。
	pub fn enable_display(&mut self) {
		let display = self
			.display
			.clone()
			.unwrap_or_else(|| std::sync::Arc::new(crate::display::DisplayControl::new()));
		// SAFETY: instance 有效；扩展内存已按 ClientExt 预留；Arc 由 self 持有。
		unsafe {
			let context = (*self.instance).context;
			if !context.is_null() {
				ext_slot_mut(context).display = std::sync::Arc::as_ptr(&display);
			}
			// 与剪贴板共用同一个钩子（重复设置是覆盖，无害）。
			(*self.instance).LoadChannels = Some(load_channels_trampoline);
		}
		self.display = Some(display);
	}

	/// 把 FreeRDP 连接错误码归类成更可读的 [`RdpError`].
	///
	/// FreeRDP 的 `freerdp_get_last_error` 返回 `MAKE_FREERDP_ERROR(CONNECT, x)`
	/// 包装后的值（高 16 位是类别），低 16 位才是 `ERRCONNECT_*`。
	fn classify_connect_error(code: u32, message: String) -> RdpError {
		// `freerdp_get_last_error` 返回的是 `MAKE_FREERDP_ERROR(类别, 码)`，
		// 高位带类别标记（实测连接失败给出 0x00020001）。低 16 位才是
		// `ERRCONNECT_*` 的裸值，见 include/freerdp/error.h。
		let err = code & 0xFFFF;

		// 先处理「说清楚就能自己解决」的那批。文案按
		// `ERRCONNECT_*` 的语义写，一种情况一句，不合并——合并回去就又变成
		// 「用户名或密码不正确」这种误导性提示了。
		let auth_reason = match err {
			0x0009 // AUTHENTICATION_FAILED（NLA/CredSSP 的通用失败）
			| 0x0014 // LOGON_FAILURE
			| 0x0015 // WRONG_PASSWORD
			| 0x0016 => Some("用户名或密码不正确"), // ACCESS_DENIED
			0x000E // PASSWORD_EXPIRED
			| 0x000F => Some("密码已过期，请先在 Windows 上修改密码再连"), // PASSWORD_CERTAINLY_EXPIRED
			0x0012 => Some("该帐户已被禁用，请联系管理员"), // ACCOUNT_DISABLED
			0x0013 => Some("密码已到期，必须先修改密码才能登录"), // PASSWORD_MUST_CHANGE
			0x0017 => Some("登录受到限制（可能是登录时段或工作站限制）"), // ACCOUNT_RESTRICTION
			0x0018 => Some("帐户已被锁定，请稍后再试或联系管理员"), // ACCOUNT_LOCKED_OUT
			0x0019 => Some("帐户已过期，请联系管理员"), // ACCOUNT_EXPIRED
			0x001A => Some("该帐户没有远程桌面登录权限（「允许通过远程桌面服务登录」）"), // LOGON_TYPE_NOT_GRANTED
			0x001B => Some("没有提供凭据，或凭据缺失"), // NO_OR_MISSING_CREDENTIALS
			0x001E => Some("服务端要求更强的认证（NLA / CredSSP），当前连接不被接受"), // HYBRID_REQUIRED_BY_SERVER
			_ => None,
		};
		if let Some(reason) = auth_reason {
			return RdpError::AuthRejected {
				code,
				reason: reason.to_string(),
			};
		}

		// 剩下的是「笼统」的那批：FreeRDP 只知道失败在哪一阶段，不知道原因。
		// 把常见原因摊开写，尤其是 CredSSP 的加密 oracle 策略——它属于
		// SSPI 层失败，FreeRDP 连具体错误码都不设，只在这里写成笼统失败。
		let stage = match err {
			0x0001 => "预连接阶段失败",
			0x0003 => "连接建立后初始化失败（常见于图形层）",
			0x0006 => "TCP 连接失败",
			0x0007 => "MCS 连接初始化失败",
			0x0008 => "TLS 握手失败",
			0x000C => "安全层协商失败",
			0x000D => "传输层失败",
			0x0004 | 0x0005 => "域名解析失败",
			0x001C => "服务端激活超时",
			0x001D => "目标机器正在启动",
			_ => "",
		};
		let hint = match err {
			0x000C => {
				"常见原因：CredSSP 加密 oracle 修复策略不一致（客户端与服务端的补丁级别不同），或服务端禁用了 NLA。"
			},
			0x0008 => "常见原因：服务端只接受 NLA / TLS，或 TLS 版本不匹配。",
			0x0006 | 0x0007 | 0x000D => "常见原因：端口填错、防火墙拦截、目标机器未开机。",
			0x0001 => {
				"常见原因：认证方式与服务端不匹配（服务端可能要 NLA / CredSSP），或凭据被拒绝。"
			},
			0x0003 => "常见原因：分辨率或色深不被接受，或显示通道初始化失败。",
			_ => "",
		};

		let detail = if stage.is_empty() {
			message
		} else {
			format!("{stage}（{message}）")
		};
		let detail = if hint.is_empty() {
			detail
		} else {
			format!("{detail}\n{hint}")
		};
		RdpError::Connect {
			code,
			message: detail,
		}
	}

	/// **真正阻塞** `ms` 毫秒，只做输入发送、不处理事件。
	///
	/// [`Self::pump`] 的语义是「有事件就立刻返回」，
	/// **不能用来做按键之间的定时等待**——它一有事件就回来了，
	/// 实测按键间隔根本加不上（本该 90ms，实际 0.6ms）。
	///
	/// 组合键对时序敏感：Ctrl 按下与 V 按下挨得太近，
	/// 远端会当成同一批处理，于是 Ctrl 被丢掉、只看到字母本身
	/// （用户实测：Windows 里粘出字母 v）。这里用真正的睡眠，
	/// 且期间不碰事件循环，确保顺序与间隔都是确定的。
	pub fn input_gap(&self, ms: u32) {
		if ms > 0 {
			std::thread::sleep(std::time::Duration::from_millis(u64::from(ms)));
		}
	}

	/// 泵事件循环直到有新帧或超时。返回是否还有数据要处理。
	///
	/// 阻塞最多 `wait_ms` 毫秒。返回 `true` 表示事件循环仍在运行，
	/// `false` 表示会话已结束或出错。
	pub fn pump(&self, wait_ms: u32) -> Result<bool> {
		self.pump_with_wake(wait_ms, None)
	}

	/// 同 [`Self::pump`]，但额外等待一个输入唤醒事件：一旦 `wake` 触发就
	/// 立刻返回（不等满 `wait_ms`），好让上层马上处理命令队列。
	///
	/// 这是修「鼠标移动发涩」的关键：会话线程原先阻塞在 FreeRDP 的网络句柄上，
	/// UI 入队的 PointerMove 最多要等 `wait_ms`（30ms）才被发出。
	pub fn pump_with_wake(&self, wait_ms: u32, wake: Option<&InputWaker>) -> Result<bool> {
		// SAFETY: context 有效。
		let context = unsafe { (*self.instance).context };
		if context.is_null() {
			return Err(RdpError::Disconnected {
				reason: "context 为空".to_string(),
			});
		}

		// connect 后的接管如果没成功（drdynvc 当时还没挂好——理论不该发生，
		// 但兜底），每轮 pump 顶部再试一次；绑上后幂等，开销是一次原子读。
		// 必须先于本轮 check_event_handles：通道连接事件只能被已挂的回调看到。
		// SAFETY: instance 是本会话持有的有效指针，会话线程单线程访问。
		unsafe { crate::display::bind_channel_events(&mut *self.instance) };

		let mut handles = [ptr::null_mut::<std::ffi::c_void>(); MAXIMUM_WAIT_OBJECTS];
		// 留一格给唤醒事件；Win32 的等待上限是 64 个句柄。
		let max_freerdp = MAXIMUM_WAIT_OBJECTS - 1;
		// SAFETY: handles 缓冲至少留了一格，max_freerdp 是可用容量。
		let mut count = unsafe {
			ffi::freerdp_get_event_handles(context, handles.as_mut_ptr(), max_freerdp as u32)
		};

		if count == 0 {
			return Err(RdpError::Disconnected {
				reason: "无事件句柄".to_string(),
			});
		}

		let wake_index = wake.map(|waker| {
			let index = count;
			handles[count as usize] = waker.raw();
			count += 1;
			index
		});

		// **一次叫醒把已就绪的数据榨干**，而不是处理一轮就回上层。
		//
		// `freerdp_check_event_handles` 消化一轮事件，虚拟通道的通道数据是
		// 按 1600 字节一个 SVCC 包进来的；每轮只回一次上层的话，吞吐就被
		// 「上层每圈的耗时」除掉了。真机实测：剪贴板传文件只有 0.7 MB/s，
		// 且与请求块大小无关（256 KB / 1 MB / 4 MB 都是这个数）——正是这种
		// 「按圈限速」的特征。这里在 pump 内部连打，直到没有立刻可读的数据。
		//
		// 上限 `MAX_PUMP_ROUNDS` 保证界面不会因为一直有数据而饿死：
		// 一轮处理完就返回上层推帧/收指令。
		let mut rounds = 0u32;
		let mut first = true;
		loop {
			let wait_ms = if first { wait_ms } else { 0 };
			first = false;
			// SAFETY: handles[..count] 有效。
			let wait_result =
				unsafe { ffi::WaitForMultipleObjects(count, handles.as_ptr(), 0, wait_ms) };

			// WAIT_FAILED = 0xFFFFFFFF
			if wait_result == u32::MAX {
				return Err(RdpError::Disconnected {
					reason: "等待事件失败".to_string(),
				});
			}
			// 唤醒事件就绪：立刻回上层去 drain 输入队列，这一拍不处理网络。
			// （若同时有 FreeRDP 句柄就绪，它的下标更小、wait_result 会先返回它，
			// 那一轮照常处理网络，下一轮 0 等待再取走唤醒事件。）
			if wake_index == Some(wait_result) {
				if let Some(waker) = wake {
					waker.reset();
				}
				break;
			}
			// WAIT_TIMEOUT = 0x102：这一拍没数据。第一拍超时也要检查一次
			// （句柄集合可能漏报），之后就没什么可做的了。
			let timed_out = wait_result == WAIT_TIMEOUT;

			// SAFETY: context 有效。
			let ok = unsafe { ffi::freerdp_check_event_handles(context) };
			if ok == 0 {
				// SAFETY: context 有效。
				let code = unsafe { ffi::freerdp_get_last_error(context) };
				let message = unsafe { ffi::freerdp_get_last_error_string(code) };
				let message = if message.is_null() {
					"未知错误".to_string()
				} else {
					unsafe { std::ffi::CStr::from_ptr(message) }
						.to_string_lossy()
						.into_owned()
				};
				return Err(RdpError::Disconnected { reason: message });
			}

			rounds += 1;
			if timed_out || rounds >= MAX_PUMP_ROUNDS {
				break;
			}
		}

		self.flush_clipboard();

		Ok(true)
	}

	/// 服务端带宽测量窗口的累计结果，换算成 kbps。
	///
	/// `None` 表示还没收到任何窗口。这是**实测**带宽（服务端发起窗口、我们
	/// 统计窗口内收到的字节），比任何估算都准；缺点是只在服务端主动测量时
	/// 才有样本（Windows 主机在会话期内一直在测）。
	#[must_use]
	pub fn bandwidth_kbps(&self) -> Option<u64> {
		self.net.kbps()
	}

	/// 网络特征检测（autodetect）的当前读数。
	///
	/// 返回 `(平均 RTT 毫秒, 最低 RTT 毫秒, 有效带宽 kbps)`。
	///
	/// RTT 来自 FreeRDP 自己的 `RTT Measure Request` 往返
	/// （`autodetect.c::recv_rtt_measure_response`）。**实测 Windows 主机在
	/// continuous 阶段只发带宽测量、不发 RTT 请求**，所以这两个值通常是 0；
	/// 带宽则来自服务端持续发起的测量窗口（见 `on_bandwidth_measure_result`），
	/// 它是实测值，`netCharBandwidth` 那个字段在 3.32.1 里没有任何写入点。
	///
	/// 会话线程调（与 `pump` 同线程）。
	#[must_use]
	pub fn autodetect_stats(&self) -> Option<(u32, u32, u32)> {
		if self.instance.is_null() {
			return None;
		}
		// SAFETY: instance 有效；context 与 autodetect 由 FreeRDP 自己持有，
		// 生命周期覆盖会话。只读 UINT32。
		unsafe {
			let context = (*self.instance).context;
			if context.is_null() {
				return None;
			}
			let autodetect = (*context).autodetect;
			if autodetect.is_null() {
				return None;
			}
			Some((
				(*autodetect).netCharAverageRTT,
				(*autodetect).netCharBaseRTT,
				u32::try_from(self.bandwidth_kbps().unwrap_or(0)).unwrap_or(u32::MAX),
			))
		}
	}

	/// 请求远端切换桌面分辨率（S8-64）。
	///
	/// `dpi_scale` 与建连时 GCC 的 `DesktopScaleFactor` 保持一致（默认 100）。
	/// **必须在会话线程调**：`DispClientContext` 不是 `Send`，和剪贴板同理。
	/// 通道没连上时返回错误，调用方据此提示，而不是静默吞掉。
	pub fn resize_desktop(&self, width: u32, height: u32, dpi_scale: u32) -> Result<()> {
		let Some(display) = self.display.clone() else {
			return Err(RdpError::Gdi(
				"没有启用动态分辨率（先在 connect 之前调 enable_display）".to_string(),
			));
		};
		display.set_size(width, height, dpi_scale)
	}

	/// 动态分辨率通道是否已连上。
	pub fn display_connected(&self) -> bool {
		self.display
			.clone()
			.is_some_and(|display| display.is_connected())
	}

	/// 把待发的剪贴板文本发往远端（S8-63）。
	///
	/// **必须在会话线程调**——`CliprdrClientContext` 不是 `Send`，
	/// 和输入注入同理。每帧一次，没待发内容就是空转。
	/// 立刻把待发的剪贴板内容上报一次（不等到下一帧）。
	///
	/// 供「送文本 + 让远端粘贴」这类必须**严格保序**的场景调用：
	/// 按键走输入通道是立即的，而内容若留在 `pending_out` 里就要等下一次
	/// 泵循环才发出去——那样远端会先收到粘贴动作、再收到内容，
	/// 粘出来是空白。`flush_clipboard` 是私有的，这里是给会话线程的入口。
	pub fn flush_clipboard_now(&self) {
		self.flush_clipboard();
	}

	fn flush_clipboard(&self) {
		let Some(clipboard) = self.clipboard.clone() else {
			return;
		};
		// 通道还没打开就等下一帧——`openDataList` 要握手之后才被填，
		// 所以接管必然晚于 `connect`。接管成功后就不再查通道表。
		let bound = self
			.clipboard_bound
			.load(std::sync::atomic::Ordering::Relaxed);
		if !bound {
			// SAFETY: instance 有效；只在会话线程里被调用。
			// SAFETY: instance 有效，且只在会话线程里调用（pump 的契约）。
			let ok = unsafe { clipboard.try_bind(&mut *self.instance) };
			self.clipboard_bound
				.store(ok, std::sync::atomic::Ordering::Relaxed);
			if !ok {
				return;
			}
		}
		// 拿 context->channels → 通道接口，指针类型转换后交给剪贴板模块
		// SAFETY: instance 有效，connected 为真时 context 非空。
		let interface = unsafe {
			let channels = (*self.instance).context.as_ref().map(|c| c.channels);
			channels
				.filter(|channels| !channels.is_null())
				.map(|channels| {
					ffi::freerdp_channels_get_static_channel_interface(
						channels,
						c"cliprdr".as_ptr(),
					)
				})
				.filter(|interface| !interface.is_null())
		};
		let context = interface.map(|ptr| unsafe { &mut *(ptr as *mut ffi::CliprdrClientContext) });
		clipboard.flush_outgoing(context);
	}

	/// 取走远端剪贴板文本（S8-63）。`None` 表示没有新内容。
	pub fn take_remote_clipboard(&self) -> Option<String> {
		self.clipboard.as_ref()?.take_remote()
	}

	/// 上一条上报的内容**是否已经应答出去了**。
	///
	/// 仅用于诊断与自我验证；**注入 Ctrl+V 的判据是
	/// [`Self::clipboard_format_list_acked`]**——等这个会形成死锁。
	pub fn clipboard_remote_took_data(&self) -> bool {
		self.clipboard
			.as_ref()
			.is_some_and(|clipboard| clipboard.remote_took_data())
	}

	/// 服务端是否已确认我们最近一次上报的格式列表。
	///
	/// **注入 Ctrl+V 之前必须等它为 `true`**：服务端只在用户粘贴时
	/// 才发 `CB_FORMAT_DATA_REQUEST` 索要数据，而那次粘贴正是
	/// 我们注入的按键。先按键后上报 = 远端粘贴到空剪贴板，
	/// 且永远等不到取数请求。
	pub fn clipboard_format_list_acked(&self) -> bool {
		self.clipboard
			.as_ref()
			.is_some_and(|clipboard| clipboard.format_list_acked())
	}

	/// 服务端有没有主动广播过剪贴板变化（远端 → 本地方向是否可用）。
	pub fn clipboard_server_broadcast(&self) -> bool {
		self.clipboard
			.as_ref()
			.is_some_and(|clipboard| clipboard.server_broadcast_ever())
	}

	/// 发送一段文本到远端剪贴板（S8-63）。
	pub fn send_clipboard(&self, text: String) {
		if let Some(clipboard) = &self.clipboard {
			clipboard.send_text(text);
		}
	}

	/// 发送一组本地文件到远端剪贴板（S10）。
	pub fn send_clipboard_files(&self, files: Vec<crate::clipboard::LocalFile>) {
		if let Some(clipboard) = &self.clipboard {
			clipboard.send_files(files);
		}
	}

	/// 会话是否已断开。
	pub fn is_disconnected(&self) -> bool {
		// SAFETY: context 有效。
		unsafe { (*self.instance).context.as_ref() }
			.map(|c| unsafe { ffi::freerdp_shall_disconnect_context(c) != 0 })
			.unwrap_or(true)
	}

	/// 发一个输入事件（按键 / 指针 / 滚轮）。
	///
	/// 必须在**创建它的线程**里调用——`RdpClient` 不是 `Send`，FreeRDP 也
	/// 要求输入与事件泵同线程。app 侧靠 `rdp_session` 的专用线程保证这点。
	///
	/// 未连接或拿不到 `rdpInput` 时返回错误，不静默丢弃——界面据此能提示
	/// 「会话已断开」，而不是让用户对着没反应的画面点。
	pub fn send_input(&self, event: InputEvent) -> Result<()> {
		if !self.connected {
			return Err(RdpError::Disconnected {
				reason: "尚未连接".to_string(),
			});
		}

		// SAFETY: instance 由 Self 持有且非空；connect 成功后 context 有效。
		let context = unsafe { (*self.instance).context };
		if context.is_null() {
			return Err(RdpError::Disconnected {
				reason: "context 为空".to_string(),
			});
		}
		// SAFETY: context 有效，input 由 rdpRdp 持有。
		let input = unsafe { (*context).input };
		if input.is_null() {
			return Err(RdpError::Input("输入接口尚未就绪".to_string()));
		}

		let ok = if let InputEvent::Key { key, down, repeat } = event {
			// 走 `_ex`：扩展位与 KBD_FLAGS_* 的组装交给 FreeRDP，
			// 我们只负责把「哪个键 + 按下/抬起/重复」说清楚
			// SAFETY: input 非空，回调是 FreeRDP 自己的实现。
			unsafe {
				ffi::freerdp_input_send_keyboard_event_ex(
					input,
					down as ffi::BOOL,
					repeat as ffi::BOOL,
					key.scancode().as_u32(),
				)
			}
		} else {
			let (Some(flags), Some((x, y))) = (event.mouse_flags(), event.position()) else {
				return Err(RdpError::Input("指针事件缺少坐标或标志位".to_string()));
			};
			// SAFETY: input 非空。
			unsafe { ffi::freerdp_input_send_mouse_event(input, flags, x, y) }
		};

		if ok == 0 {
			return Err(RdpError::Input("远端拒绝或通道已关闭".to_string()));
		}
		Ok(())
	}

	/// 取最新一帧与它的序号（拷贝）。
	///
	/// 序号让调用方能跳过「还是上一帧」的情况——帧数据是整屏拷贝，
	/// 每帧无条件重取既费内存又费带宽。
	pub fn latest_frame(&self) -> Option<(u64, FrameBuffer)> {
		let guard = self.state.frame.lock().ok()?;
		let seq = self
			.state
			.frame_seq
			.load(std::sync::atomic::Ordering::Acquire);
		guard.frame.as_ref().map(|f| {
			(
				seq,
				FrameBuffer {
					width: f.width,
					height: f.height,
					stride: f.stride,
					data: f.data.clone(),
				},
			)
		})
	}

	/// 取最新一帧并**直接转成 RGBA**（不先克隆原始帧缓冲）。
	///
	/// 与 `latest_frame().and_then(|(seq, f)| to_rgba(&f))` 结果相同，但省掉
	/// 一次整屏 `FrameBuffer` 拷贝：1280×800 一帧 4 MB，每帧多拷一次纯属浪费。
	pub fn latest_frame_rgba(&self) -> Option<(u64, crate::render::RgbaFrame)> {
		let guard = self.state.frame.lock().ok()?;
		let seq = self
			.state
			.frame_seq
			.load(std::sync::atomic::Ordering::Acquire);
		let frame = guard.frame.as_ref()?;
		let rgba =
			crate::render::to_rgba_parts(frame.width, frame.height, frame.stride, &frame.data);
		if rgba.is_none() {
			// 转不出来（缓冲不完整，通常发生在分辨率刚变那一瞬）就整帧跳过：
			// 推半张空白画面比丢一帧难看得多——真机上表现为画面被撕成两半。
			tracing::debug!(
				"画面帧不完整（{}x{} stride={} 数据 {} 字节），跳过这一帧",
				frame.width,
				frame.height,
				frame.stride,
				frame.data.len()
			);
		}
		rgba.map(|rgba| (seq, rgba))
	}

	/// 取走自上次调用以来累积的脏矩形，并把它转成预乘 RGBA（`u32`）更新。
	///
	/// 只转换/返回脏矩形那块像素（典型交互是几百×几百，而非整屏 1800×1382），
	/// 是界面「流畅度」的关键路径：整屏转换在 debug 构建里一次就要十几毫秒。
	/// 没有新画面 / 没有可转换的脏区返回 `None`。
	///
	/// 缓冲不完整（分辨率刚变的那一瞬）时把脏矩形**放回去**，不丢更新——
	/// 下一帧 `end_paint` 会把它与新脏区合并。
	pub fn take_frame_update(&self) -> Option<crate::render::FrameUpdate> {
		let mut guard = self.state.frame.lock().ok()?;
		let rect = guard.dirty.take()?;
		let prepared = {
			let frame = guard.frame.as_ref()?;
			let full = rect.covers(frame.width, frame.height);
			crate::render::to_rgba_u32_rect(
				frame.width,
				frame.height,
				frame.stride,
				&frame.data,
				rect,
			)
			.map(|pixels| crate::render::FrameUpdate {
				seq: self
					.state
					.frame_seq
					.load(std::sync::atomic::Ordering::Acquire),
				width: frame.width,
				height: frame.height,
				rect: rect.clamp_to(frame.width, frame.height),
				full,
				pixels,
			})
		};
		if prepared.is_none() {
			// 转换失败（缓冲不完整，通常发生在分辨率刚变那一瞬）：
			// 脏区放回去，下一帧与新脏区合并后再试，绝不丢像素。
			guard.dirty = Some(rect);
			tracing::debug!("画面帧不完整，脏区 {:?} 暂缓到下一帧", rect);
		}
		prepared
	}

	/// 取最新的光标状态与它的序号（拷贝）。
	///
	/// `Some((seq, Some(sprite)))` 表示要显示这张位图；`Some((seq, None))`
	/// 表示服务端要求**隐藏**光标（`SYSPTR_NULL`）；`None` 表示还从没收到过
	/// 任何光标消息，此时界面该继续用本机光标。
	///
	/// 序号让界面只在**状态变了**时重传纹理——光标位图很小，但鼠标移动很频繁，
	/// 每帧无条件重传纯属浪费。
	pub fn latest_cursor(&self) -> Option<(u64, Option<CursorSprite>)> {
		read_cursor(&self.state)
	}

	/// 当前帧序号。`0` 表示还没有过任何一帧。
	///
	/// 界面先比这个值，与上次渲染时相同就什么都不用做。
	pub fn frame_seq(&self) -> u64 {
		self.state
			.frame_seq
			.load(std::sync::atomic::Ordering::Acquire)
	}

	/// 是否观察到过分辨率变更。
	pub fn resized(&self) -> bool {
		self.state
			.resized
			.load(std::sync::atomic::Ordering::Acquire)
	}
}

impl Drop for RdpClient {
	fn drop(&mut self) {
		// SAFETY: instance 有效。
		unsafe {
			if self.connected {
				ffi::freerdp_disconnect(self.instance);
			}
			ffi::freerdp_context_free(self.instance);
			ffi::freerdp_free(self.instance);
		}
	}
}

// ==================== 回调 trampoline ====================

/// 从 context 扩展内存取回 `ClientState`。
///
/// SAFETY: `context` 必须是我们用 [`RdpClient::new`] 创建、且扩展内存里
/// 写入了有效 `*const ClientState` 的 context。
unsafe fn state_of(context: *mut ffi::rdpContext) -> &'static ClientState {
	let ext = unsafe { ext_slot(context) };
	// SAFETY: 指针由 RdpClient 持有其 Arc，生命周期覆盖整个会话。
	unsafe { &*ext.state }
}

/// `ContextNew`：挂载 PreConnect / PostConnect / PostDisconnect。
///
/// SAFETY: 由 FreeRDP 调用，instance/context 有效。
unsafe extern "C" fn context_new_trampoline(
	instance: *mut ffi::freerdp,
	_context: *mut ffi::rdpContext,
) -> ffi::BOOL {
	// SAFETY: instance 有效，且只在 ContextNew 时调用一次。
	unsafe {
		(*instance).PreConnect = Some(pre_connect_trampoline);
		(*instance).PostConnect = Some(post_connect_trampoline);
		(*instance).PostDisconnect = Some(post_disconnect_trampoline);
	}
	1
}

/// `LoadChannels` 钩子：FreeRDP 在连接过程中**重建 channels 之后**调它。
///
/// 通道必须在这里装——这是channels 刚建好、握手还没开始的位置。
/// 返回值：剪贴板装不上也返回 TRUE，因为它是可选能力，不该拖垮画面与输入。
unsafe extern "C" fn load_channels_trampoline(instance: *mut ffi::freerdp) -> ffi::BOOL {
	// SAFETY: instance 有效；扩展内存已按 ClientExt 预留。
	// ① addin provider：disp / rdpgfx 都靠它按名字找到插件入口。
	//    全局只有一个 provider，必须在这里一处注册认两个名字；
	//    重复注册只是覆盖函数指针，幂等。
	// SAFETY: 符号由 FreeRDP 导出。
	unsafe {
		ffi::freerdp_register_addin_provider(Some(crate::display::daisy_addin_provider), 0);
	}
	// ② GFX 图形管线（弱网优化）：改发 RemoteFX/progressive 编码流。
	//    装不上不拖垮画面与输入——退回裸位图更新而已。
	if let Err(error) = unsafe { crate::gfx::prepare(&mut *instance) } {
		tracing::warn!("GFX 通道装载失败：{error}");
	}
	// ③ 装 drdynvc：disp / rdpgfx 都是 DVC 插件，插件入口靠它在通道打开时
	//    按名字查出来。**无条件装**——原先在 display.prepare 里装，但
	//    display 是可选能力，rdpgfx 没有它也得能挂上。
	// SAFETY: channels/settings 由 FreeRDP 建好（channels 刚重建）；入口是库里导出的函数。
	{
		let channels = unsafe { (*instance).context.as_ref() }.map(|c| c.channels);
		let settings = unsafe { (*instance).context.as_ref() }.map(|c| c.settings);
		match (channels, settings) {
			(Some(channels), Some(settings)) if !channels.is_null() && !settings.is_null() => {
				// SAFETY: channels/settings 非空。
				let rc = unsafe {
					ffi::freerdp_channels_client_load_ex(
						channels,
						settings,
						Some(ffi::drdynvc_VirtualChannelEntryEx),
						std::ptr::null_mut(),
					)
				};
				if rc != 0 {
					tracing::warn!("加载 drdynvc 通道失败（返回 {rc}）");
				}
			},
			_ => tracing::warn!("LoadChannels 被调但 channels/settings 还没建好"),
		}
	}
	// ④ 动态分辨率（S8-64，可选）。
	if let Some(display) = unsafe { display_of(instance) } {
		match unsafe { display.prepare(&mut *instance) } {
			Ok(()) => {},
			// 与剪贴板一致：分辨率是可选能力，装不上不该拖垮画面与输入
			Err(error) => tracing::warn!("动态分辨率通道装载失败：{error}"),
		}
	}
	// ⑤ 剪贴板（S8-63，可选）。
	// SAFETY: 同上。
	let Some(clipboard) = (unsafe { clipboard_of(instance) }) else {
		return 1;
	};
	// SAFETY: instance 有效，此时 channels 已由 FreeRDP 建好。
	match clipboard.install(unsafe { &mut *instance }) {
		Ok(()) => 1,
		Err(error) => {
			// 返回 FALSE 会让整个连接失败——剪贴板不该拖垮画面与输入
			tracing::warn!("剪贴板通道装载失败：{error}");
			1
		},
	}
}

/// 从 context 扩展内存取回动态分辨率句柄。`None` 表示没启用。
///
/// SAFETY: instance 必须是我们创建的、扩展内存已按 `ClientExt` 预留。
unsafe fn display_of(
	instance: *mut ffi::freerdp,
) -> Option<&'static crate::display::DisplayControl> {
	// SAFETY: instance 有效。
	let context = unsafe { (*instance).context };
	if context.is_null() {
		return None;
	}
	// SAFETY: context 有效，扩展内存已预留。
	let ext = unsafe { ext_slot(context) };
	if ext.display.is_null() {
		return None;
	}
	// SAFETY: 指针由 RdpClient 的 Arc 持有，生命周期覆盖整个会话。
	Some(unsafe { &*ext.display })
}

/// 从 context 扩展内存取回剪贴板。`None` 表示还没启用剪贴板。
///
/// SAFETY: instance 必须是我们创建的、扩展内存已按 `ClientExt` 预留。
unsafe fn clipboard_of(
	instance: *mut ffi::freerdp,
) -> Option<&'static crate::clipboard::Clipboard> {
	// SAFETY: instance 有效。
	let context = unsafe { (*instance).context };
	if context.is_null() {
		return None;
	}
	// SAFETY: context 有效，扩展内存已预留。
	let ext = unsafe { ext_slot(context) };
	if ext.clipboard.is_null() {
		return None;
	}
	// SAFETY: 指针由 RdpClient 的 Arc 持有，生命周期覆盖整个会话。
	Some(unsafe { &*ext.clipboard })
}

/// `PreConnect`：**明确关掉**「忽略证书」这条路（S8-65 已接管校验）。
///
/// 这个开关此前是硬开的（PLAN R17）：自签名测试机不关它连不上。现在改由
/// [`crate::certificate`] 判定——首连接受并记录、指纹变了就拒绝，
/// 所以这里反而要把它设回 0，否则 FreeRDP 会在走到回调之前就直接放行
/// （`tls.c` 里 `IgnoreCertificate` 分支在回调之前）。
///
/// SAFETY: 由 FreeRDP 调用，instance 有效。
unsafe extern "C" fn pre_connect_trampoline(instance: *mut ffi::freerdp) -> ffi::BOOL {
	// SAFETY: instance/context 有效。
	unsafe {
		let settings = (*instance).context.as_ref().map(|c| c.settings);
		match settings {
			Some(s) => ffi::freerdp_settings_set_bool(
				s,
				ffi::FreeRDP_Settings_Keys_Bool::FreeRDP_IgnoreCertificate,
				0,
			),
			None => 0,
		}
	}
}

/// `VerifyCertificateEx`：遇到**库里没有记录**的证书时调用。
///
/// 返回 `2`（只接受本次会话）而不是 `1`（接受并写盘）——事实来源是 Daisy
/// 自己的库，不能让 FreeRDP 另外存一份 `known_hosts`，否则同一台机器在
/// 别处连过一次，这里的判定就变得不可解释了。
///
/// SAFETY: 由 FreeRDP 调用；各指针按 C 约定可能为 NULL。
unsafe extern "C" fn verify_certificate_trampoline(
	instance: *mut ffi::freerdp,
	host: *const std::os::raw::c_char,
	port: u16,
	_common_name: *const std::os::raw::c_char,
	subject: *const std::os::raw::c_char,
	issuer: *const std::os::raw::c_char,
	fingerprint: *const std::os::raw::c_char,
	flags: u32,
) -> u32 {
	// SAFETY: instance 有效；各 C 字符串由调用方持有，只读。
	unsafe {
		verify_certificate(
			instance,
			host,
			port,
			subject,
			issuer,
			fingerprint,
			flags,
			"未知证书",
		)
	}
}

/// `VerifyChangedCertificateEx`：证书与 FreeRDP 自己记录的不一致时调用。
///
/// FreeRDP 的 `known_hosts` 里有旧记录**不代表我们信它**——旧值只写进日志，
/// 判定仍然只看 Daisy 库里存的指纹。
///
/// SAFETY: 同 [`verify_certificate_trampoline`]。
unsafe extern "C" fn verify_changed_certificate_trampoline(
	instance: *mut ffi::freerdp,
	host: *const std::os::raw::c_char,
	port: u16,
	_common_name: *const std::os::raw::c_char,
	subject: *const std::os::raw::c_char,
	issuer: *const std::os::raw::c_char,
	new_fingerprint: *const std::os::raw::c_char,
	old_subject: *const std::os::raw::c_char,
	_old_issuer: *const std::os::raw::c_char,
	old_fingerprint: *const std::os::raw::c_char,
	flags: u32,
) -> u32 {
	// 旧值只作日志线索：说明这台机器在**别的客户端**里被信任过
	// SAFETY: 两个指针都由 FreeRDP 提供，可能为 NULL，`c_string` 已处理。
	let (old_subject, old_fingerprint) =
		unsafe { (c_string(old_subject), c_string(old_fingerprint)) };
	tracing::debug!(
		"[证书] FreeRDP 自有记录与本次不同：旧主体 {} 旧指纹 {}",
		old_subject,
		crate::certificate::format_fingerprint(&crate::certificate::normalize(&old_fingerprint))
	);

	// SAFETY: 同 `verify_certificate_trampoline`。
	unsafe {
		verify_certificate(
			instance,
			host,
			port,
			subject,
			issuer,
			new_fingerprint,
			flags,
			"证书变更",
		)
	}
}

/// 两个证书回调的共同实现。返回 FreeRDP 期望的 `DWORD`：2 = 仅本次接受，0 = 拒绝。
///
/// SAFETY: 调用方保证 `instance` 有效。
#[allow(clippy::too_many_arguments)]
unsafe fn verify_certificate(
	instance: *mut ffi::freerdp,
	host: *const std::os::raw::c_char,
	port: u16,
	subject: *const std::os::raw::c_char,
	issuer: *const std::os::raw::c_char,
	fingerprint: *const std::os::raw::c_char,
	flags: u32,
	source: &str,
) -> u32 {
	// `VERIFY_CERT_FLAG_FP_IS_PEM`：说明设置里要求传 PEM 而不是指纹。
	// 我们没开 `CertificateCallbackPreferPEM`，正常走不到；真走到了就拒绝——
	// 拿 PEM 文本当指纹比对必然失配，至少要让它失败得明明白白。
	const VERIFY_CERT_FLAG_FP_IS_PEM: u32 = 0x200;
	if flags & VERIFY_CERT_FLAG_FP_IS_PEM != 0 {
		tracing::error!("[证书] FreeRDP 传的是 PEM 而非指纹，无法比对，拒绝连接");
		return 0;
	}

	// SAFETY: 各指针由 FreeRDP 提供，可能为 NULL，`c_string` 已处理。
	let fingerprint = unsafe { c_string(fingerprint) };
	if fingerprint.is_empty() {
		tracing::error!("[证书] 回调没有给出指纹（{source}），拒绝连接");
		return 0;
	}

	// SAFETY: instance 有效，扩展内存已按 ClientExt 预留。
	let guard = unsafe {
		let context = (*instance).context;
		if context.is_null() {
			return 0;
		}
		let ext = ext_slot(context);
		if ext.certificate.is_null() {
			return 0;
		}
		&*ext.certificate
	};

	// 握手时会话可能还没完全建立，host 偶尔为空——用空串不影响判定（判定只看指纹）
	// SAFETY: 同上面的 c_string 调用。
	let (host, subject, issuer) = unsafe { (c_string(host), c_string(subject), c_string(issuer)) };
	let accepted = guard.observe(
		&host,
		port,
		&fingerprint,
		Some(subject).filter(|text| !text.is_empty()),
		Some(issuer).filter(|text| !text.is_empty()),
	);

	tracing::info!(
		"[证书] {source}：{}:{} → {}",
		host,
		port,
		if accepted {
			"接受（仅本次）"
		} else {
			"拒绝（指纹与记录不符）"
		}
	);

	if accepted { 2 } else { 0 }
}

/// 读一个可能为 NULL 的 C 字符串；NULL 当空串。
///
/// SAFETY: `ptr` 要么为 NULL，要么是 NUL 结尾的有效 C 字符串。
unsafe fn c_string(ptr: *const std::os::raw::c_char) -> String {
	if ptr.is_null() {
		return String::new();
	}
	// SAFETY: 调用方保证非 NULL 时是有效 C 字符串。
	unsafe { std::ffi::CStr::from_ptr(ptr) }
		.to_string_lossy()
		.into_owned()
}

/// `PostConnect`：初始化 GDI，挂绘制回调。
///
/// SAFETY: 由 FreeRDP 调用，instance 有效。
unsafe extern "C" fn post_connect_trampoline(instance: *mut ffi::freerdp) -> ffi::BOOL {
	// SAFETY: gdi_init 用 XRGB32 格式初始化图形层。
	let ok = unsafe { ffi::gdi_init(instance, PIXEL_FORMAT_XRGB32) };
	if ok == 0 {
		return 0;
	}

	// GFX 管线要从这里回查 gdi（DrdynvcClientContext 里拿不到 rdpContext）。
	// SAFETY: context 由 FreeRDP 建好，非空。
	unsafe { crate::gfx::note_context((*instance).context) };

	// SAFETY: context/update 有效。
	unsafe {
		let context = (*instance).context;
		let update = (*context).update;
		if update.is_null() {
			return 0;
		}
		(*update).BeginPaint = Some(begin_paint_trampoline);
		(*update).EndPaint = Some(end_paint_trampoline);
		(*update).DesktopResize = Some(desktop_resize_trampoline);

		// 光标：RDP 把它当独立消息发，不合成进画面，得自己收自己画
		let pointer = (*update).pointer;
		if !pointer.is_null() {
			(*pointer).PointerPosition = Some(pointer_position_trampoline);
			(*pointer).PointerSystem = Some(pointer_system_trampoline);
			(*pointer).PointerColor = Some(pointer_color_trampoline);
			(*pointer).PointerNew = Some(pointer_new_trampoline);
			(*pointer).PointerCached = Some(pointer_cached_trampoline);
			(*pointer).PointerLarge = Some(pointer_large_trampoline);
		} else {
			tracing::warn!("update->pointer 为空，光标不会显示");
		}
	}
	1
}

/// 由（指针, 长度）造切片。空指针或零长度给空切片——
/// 上游数据不可信，不能让它变成 UB。
unsafe fn slice_from<'a>(data: *const u8, length: usize) -> &'a [u8] {
	if data.is_null() || length == 0 {
		return &[];
	}
	unsafe { std::slice::from_raw_parts(data, length) }
}

/// 解码并缓存一张光标位图。
///
/// `cache_index` 是这条消息里的服务端缓存下标：留一份进 [`ClientState::cursor_cache`]，
/// 之后同一个形状再切回来时服务端只会发 `Pointer Cached Update`（只有下标），
/// 得从这份表里取回位图。
fn store_cursor(
	state: &ClientState,
	bitmap: &CursorBitmap<'_>,
	bpp: u16,
	cache_index: Option<u32>,
) {
	match decode(bitmap, bpp) {
		Some(sprite) => {
			tracing::debug!(
				"收到光标位图：{}x{} 热点({}, {}) {bpp}bpp 下标{cache_index:?}",
				sprite.width,
				sprite.height,
				sprite.hot_x,
				sprite.hot_y
			);
			if let Some(index) = cache_index
				&& let Ok(mut cache) = state.cursor_cache.lock()
			{
				// 缓存满了就整体清掉再放：光标位图都很小（几十 KB），
				// 宁可偶尔重新下发，也不要因为占满而让新形状存不进去。
				if cache.len() >= CURSOR_CACHE_MAX {
					tracing::debug!("光标缓存已满（{CURSOR_CACHE_MAX} 条），清空后重放");
					cache.clear();
				}
				cache.insert(index, sprite.clone());
			}
			if let Ok(mut slot) = state.cursor.lock() {
				*slot = Some(sprite);
				state
					.cursor_seq
					.fetch_add(1, std::sync::atomic::Ordering::Release);
			}
		},
		None => tracing::warn!(
			"光标位图解码失败（{bpp} bpp，{}x{}）",
			bitmap.width,
			bitmap.height
		),
	}
}

/// 按服务端下标取回之前见过的光标位图，并把它设为当前光标。
///
/// 返回 `false` 表示缓存里没有这张图（服务端换了下标分配策略，或我们中途
/// 清过缓存）——此时保持现有形状不变，好过画出一个错的形状。
fn restore_cached_cursor(state: &ClientState, index: u32) -> bool {
	let Some(sprite) = state
		.cursor_cache
		.lock()
		.ok()
		.and_then(|cache| cache.get(&index).cloned())
	else {
		tracing::warn!("光标切到缓存下标 {index}，但本地没有这张位图");
		return false;
	};
	tracing::debug!(
		"光标切到缓存下标 {index}：{}x{}",
		sprite.width,
		sprite.height
	);
	if let Ok(mut slot) = state.cursor.lock() {
		*slot = Some(sprite);
		state
			.cursor_seq
			.fetch_add(1, std::sync::atomic::Ordering::Release);
	}
	true
}

/// `Pointer Position Update`：只报位置，不带位图。
///
/// 位置我们本来就知道（每次移动都是自己发出去的），所以这里只记一笔日志；
/// 服务端偶尔会主动挪位置（分辨率变化后的重定位），真要跟随时再接。
unsafe extern "C" fn pointer_position_trampoline(
	_context: *mut ffi::rdpContext,
	pointer: *const ffi::POINTER_POSITION_UPDATE,
) -> ffi::BOOL {
	let update = unsafe { pointer.as_ref() };
	if let Some(update) = update {
		tracing::trace!("光标位置更新：({}, {})", update.xPos, update.yPos);
	}
	1
}

/// 读当前光标状态（序号 + 可选的位图）。
///
/// 序号 0 表示还从没收到过任何光标消息——此时返回 `None`，不能当成
/// 「服务端要求隐藏」。
fn read_cursor(state: &ClientState) -> Option<(u64, Option<CursorSprite>)> {
	let guard = state.cursor.lock().ok()?;
	let seq = state.cursor_seq.load(std::sync::atomic::Ordering::Acquire);
	if seq == 0 {
		return None;
	}
	Some((seq, guard.clone()))
}

/// 服务端要求隐藏光标（`SYSPTR_NULL`）：清掉当前位图并推进序号。
///
/// **必须推进序号**：界面靠 `latest_cursor()` 的序号变化得知状态变了；
/// 只清槽位不推进的话，`latest_cursor()` 直接返回 `None`，界面永远收不到
/// 「隐藏」这条指令，会继续画上一张过期光标。已经处于隐藏状态时不重复推进。
fn hide_cursor(state: &ClientState) {
	let Ok(mut slot) = state.cursor.lock() else {
		return;
	};
	let already_hidden =
		slot.is_none() && state.cursor_seq.load(std::sync::atomic::Ordering::Acquire) != 0;
	if already_hidden {
		return;
	}
	*slot = None;
	state
		.cursor_seq
		.fetch_add(1, std::sync::atomic::Ordering::Release);
	tracing::debug!("服务端要求隐藏光标");
}

/// `Pointer System Pointer Update`：`SYSPTR_NULL` 表示服务端让光标消失。
unsafe extern "C" fn pointer_system_trampoline(
	context: *mut ffi::rdpContext,
	pointer: *const ffi::POINTER_SYSTEM_UPDATE,
) -> ffi::BOOL {
	if let Some(update) = unsafe { pointer.as_ref() }
		&& update.type_ == 0
	{
		hide_cursor(unsafe { state_of(context) });
	}
	1
}

/// `Pointer Color Update`（RDP 5.0 的经典光标，1bpp AND/XOR 双掩码）。
unsafe extern "C" fn pointer_color_trampoline(
	context: *mut ffi::rdpContext,
	pointer: *const ffi::POINTER_COLOR_UPDATE,
) -> ffi::BOOL {
	let Some(update) = (unsafe { pointer.as_ref() }) else {
		return 1;
	};
	let bitmap = CursorBitmap {
		width: update.width,
		height: update.height,
		hot_x: update.hotSpotX,
		hot_y: update.hotSpotY,
		xor_mask: unsafe { slice_from(update.xorMaskData, update.lengthXorMask as usize) },
		and_mask: unsafe { slice_from(update.andMaskData, update.lengthAndMask as usize) },
	};
	store_cursor(
		unsafe { state_of(context) },
		&bitmap,
		1,
		Some(u32::from(update.cacheIndex)),
	);
	1
}

/// `Pointer Large Update`（RDP 8.0 的大光标，位深由 `xorBpp` 给）。
unsafe extern "C" fn pointer_large_trampoline(
	context: *mut ffi::rdpContext,
	pointer: *const ffi::POINTER_LARGE_UPDATE,
) -> ffi::BOOL {
	let Some(update) = (unsafe { pointer.as_ref() }) else {
		return 1;
	};
	let bitmap = CursorBitmap {
		width: update.width,
		height: update.height,
		hot_x: update.hotSpotX,
		hot_y: update.hotSpotY,
		xor_mask: unsafe { slice_from(update.xorMaskData, update.lengthXorMask as usize) },
		and_mask: unsafe { slice_from(update.andMaskData, update.lengthAndMask as usize) },
	};
	store_cursor(
		unsafe { state_of(context) },
		&bitmap,
		update.xorBpp,
		Some(u32::from(update.cacheIndex)),
	);
	1
}

/// `Pointer Attribute Update`：`xorBpp` 在外层，颜色属性是经典光标结构。
unsafe extern "C" fn pointer_new_trampoline(
	context: *mut ffi::rdpContext,
	pointer: *const ffi::POINTER_NEW_UPDATE,
) -> ffi::BOOL {
	let Some(update) = (unsafe { pointer.as_ref() }) else {
		return 1;
	};
	let attr = &update.colorPtrAttr;
	let bitmap = CursorBitmap {
		width: attr.width,
		height: attr.height,
		hot_x: attr.hotSpotX,
		hot_y: attr.hotSpotY,
		xor_mask: unsafe { slice_from(attr.xorMaskData, attr.lengthXorMask as usize) },
		and_mask: unsafe { slice_from(attr.andMaskData, attr.lengthAndMask as usize) },
	};
	store_cursor(
		unsafe { state_of(context) },
		&bitmap,
		update.xorBpp as u16,
		Some(u32::from(attr.cacheIndex)),
	);
	1
}

/// `Pointer Cached Update`：**只给缓存下标，不带位图**。
///
/// 这是「光标形状卡住不换回」的根源：服务端对一个已经下发过的形状，
/// 第二次切回来时只发下标（`PTR_MSG_TYPE_CACHED`），不再重复发位图。
/// 之前这里只记了条trace 就返回，于是形状一直停在上一次真正拿到过位图的那一个
/// ——比如移出窗口边缘后箭头不回来。
///
/// 位图从我们自己的 [`ClientState::cursor_cache`] 取：FreeRDP 自带的
/// `pointer_cache` 在这里帮不上忙，因为它的写入回调（`update_pointer_color` 等）
/// 已经在 `PostConnect` 里被我们覆盖，缓存永远不会被填。
unsafe extern "C" fn pointer_cached_trampoline(
	context: *mut ffi::rdpContext,
	pointer: *const ffi::POINTER_CACHED_UPDATE,
) -> ffi::BOOL {
	if let Some(update) = unsafe { pointer.as_ref() } {
		restore_cached_cursor(unsafe { state_of(context) }, update.cacheIndex);
	}
	1
}

/// `PostDisconnect`：释放 GDI。
///
/// SAFETY: 由 FreeRDP 调用，instance 有效。
unsafe extern "C" fn post_disconnect_trampoline(instance: *mut ffi::freerdp) {
	// 先解除 GFX 管线与主缓冲的挂接，再放 gdi——顺序反了 rdpgfx
	// 插件手里会留下 dangling 的 gdi 指针。
	crate::gfx::shutdown();
	// 清掉通道绑定的全局锁存：下一场会话是新的 drdynvc 上下文，
	// 锁存不清会把新会话的通道连接回调整个跳过（见 reset_channel_binding）。
	crate::display::reset_channel_binding();
	// SAFETY: instance 有效。
	unsafe { ffi::gdi_free(instance) };
}

/// `BeginPaint`：标记无效区域。
///
/// SAFETY: 由 FreeRDP 调用，context 有效。
unsafe extern "C" fn begin_paint_trampoline(context: *mut ffi::rdpContext) -> ffi::BOOL {
	// SAFETY: context 有效。
	unsafe {
		let gdi = (*context).gdi;
		if gdi.is_null() {
			return 1;
		}
		// 目前无需处理无效区域，直接返回成功
	}
	1
}

/// `EndPaint`：整屏拷贝一帧到 `ClientState`。
///
/// SAFETY: 由 FreeRDP 调用，context 有效。
unsafe extern "C" fn end_paint_trampoline(context: *mut ffi::rdpContext) -> ffi::BOOL {
	// SAFETY: context 有效。
	let gdi = unsafe { (*context).gdi };
	if gdi.is_null() {
		return 1;
	}

	// SAFETY: gdi 有效。
	let (buffer, width, height, stride) = unsafe {
		let g = &*gdi;
		(g.primary_buffer, g.width, g.height, g.stride)
	};

	if buffer.is_null() || width <= 0 || height <= 0 || stride == 0 {
		return 1;
	}

	// SAFETY: state 由我们创建，指针有效。
	let state = unsafe { state_of(context) };

	let width = width as u32;
	let height = height as u32;
	let bytes = (stride as usize).saturating_mul(height as usize);
	// SAFETY: primary_buffer 指向 stride*height 字节的可读内存。
	let data = unsafe { std::slice::from_raw_parts(buffer, bytes) };
	// FreeRDP 在 BeginPaint 时把 invalid 清零、每次绘制时并集进去
	//（官方 Mac 客户端同样靠它判断重绘范围）。读它拿本次的脏矩形。
	let invalid = unsafe { invalid_rect(gdi) };

	if let Ok(mut guard) = state.frame.lock() {
		let same_shape = guard.frame.as_ref().is_some_and(|f| {
			f.width == width && f.height == height && f.stride == stride && f.data.len() == bytes
		});
		if same_shape {
			// 复用整屏缓冲：只做一次 memcpy，不再每帧 alloc 10 MB
			if let Some(frame) = guard.frame.as_mut() {
				frame.data.copy_from_slice(data);
			}
		} else {
			guard.frame = Some(FrameBuffer {
				width,
				height,
				stride,
				data: data.to_vec(),
			});
		}

		// 首次 / 换尺寸：整屏都是新的。否则用 invalid 区域（拿不到就按整屏，
		// 宁可多传一块也不能漏像素）。
		let rect = if same_shape {
			invalid
				.map(|rect| rect.clamp_to(width, height))
				.filter(|rect| !rect.is_empty())
				.unwrap_or_else(|| crate::render::PixelRect::full(width, height))
		} else {
			crate::render::PixelRect::full(width, height)
		};
		guard.dirty = Some(match guard.dirty {
			Some(older) => older.union(rect),
			None => rect,
		});
		// 序号在锁内递增：界面比对序号与读帧之间不能有窗口，
		// 否则可能读到「新序号 + 旧帧」而漏掉一帧
		state
			.frame_seq
			.fetch_add(1, std::sync::atomic::Ordering::Release);
	}
	1
}

/// 从 GDI 的 invalid 区域读本次绘制的脏矩形（像素坐标，已扩 1px 保险）。
///
/// `gdi->primary->hdc->hwnd->invalid` 由 FreeRDP 的绘制函数并集维护；
/// `null != 0` 或指针缺失时返回 `None`。坐标是 GDI 闭区间，这里按
/// `[x, x+w)` 处理并左右各扩 1px——多画一条边无害，漏画会留残影。
unsafe fn invalid_rect(gdi: *const ffi::rdpGdi) -> Option<crate::render::PixelRect> {
	// SAFETY: 调用方保证 gdi 有效；下面逐个判空。
	unsafe {
		let gdi = &*gdi;
		let primary = gdi.primary;
		if primary.is_null() {
			return None;
		}
		let hdc = (*primary).hdc;
		if hdc.is_null() {
			return None;
		}
		let hwnd = (*hdc).hwnd;
		if hwnd.is_null() {
			return None;
		}
		let rgn = (*hwnd).invalid;
		if rgn.is_null() {
			return None;
		}
		let rgn = &*rgn;
		if rgn.null != 0 || rgn.w <= 0 || rgn.h <= 0 {
			return None;
		}
		let x = (i64::from(rgn.x) - 1).max(0);
		let y = (i64::from(rgn.y) - 1).max(0);
		let right = i64::from(rgn.x) + i64::from(rgn.w) + 1;
		let bottom = i64::from(rgn.y) + i64::from(rgn.h) + 1;
		let w = (right - x).try_into().ok()?;
		let h = (bottom - y).try_into().ok()?;
		Some(crate::render::PixelRect {
			x: x.try_into().ok()?,
			y: y.try_into().ok()?,
			w,
			h,
		})
	}
}

/// `DesktopResize`：服务端分辨率变更，重建 GDI 缓冲。
///
/// SAFETY: 由 FreeRDP 调用，context 有效。
unsafe extern "C" fn desktop_resize_trampoline(context: *mut ffi::rdpContext) -> ffi::BOOL {
	// SAFETY: context 有效。
	let (settings, gdi) = unsafe { ((*context).settings, (*context).gdi) };
	if settings.is_null() || gdi.is_null() {
		return 0;
	}

	// SAFETY: settings/gdi 有效。
	let (width, height) = unsafe {
		(
			ffi::freerdp_settings_get_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopWidth,
			),
			ffi::freerdp_settings_get_uint32(
				settings,
				ffi::FreeRDP_Settings_Keys_UInt32::FreeRDP_DesktopHeight,
			),
		)
	};

	// SAFETY: state 有效。
	let state = unsafe { state_of(context) };
	state
		.resized
		.store(true, std::sync::atomic::Ordering::Release);

	// SAFETY: gdi 有效。
	unsafe { ffi::gdi_resize(gdi, width, height) }
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 代理的 Debug 输出绝不能带密码；默认参数不带代理。
	#[test]
	fn proxy_debug_redacts_password_and_params_default_direct() {
		let params = ConnectionParams::new("10.0.0.5", "user", "secret");
		assert!(params.proxy.is_none(), "没配代理必须直连");

		let proxy = RdpProxy {
			kind: RdpProxyKind::Socks5,
			host: "127.0.0.1".to_string(),
			port: 7890,
			username: Some("alice".to_string()),
			password: Some("hunter2".to_string()),
		};
		let text = format!("{proxy:?}");
		assert!(
			text.contains("socks5://127.0.0.1:7890"),
			"应按 scheme 展示：{text}"
		);
		assert!(text.contains("alice"), "用户名可以进日志：{text}");
		assert!(!text.contains("hunter2"), "密码绝不能进日志：{text}");

		let params = params.with_proxy(proxy);
		assert_eq!(params.proxy.as_ref().map(|p| p.port), Some(7890));
		let text = format!("{params:?}");
		assert!(!text.contains("hunter2"), "整体 Debug 也不能漏密码：{text}");
	}

	/// 代理类型映射到 FreeRDP 的 `PROXY_TYPE_*` 值。
	#[test]
	fn proxy_kinds_map_to_free_rdp_types() {
		assert_eq!(PROXY_TYPE_NONE, 0);
		assert_eq!(RdpProxyKind::Socks5.free_rdp_type(), PROXY_TYPE_SOCKS);
		assert_eq!(RdpProxyKind::Http.free_rdp_type(), PROXY_TYPE_HTTP);
		assert_eq!(PROXY_TYPE_SOCKS, 2, "settings_types.h:511");
		assert_eq!(PROXY_TYPE_HTTP, 1, "settings_types.h:510");
	}

	/// 协议日志开关默认关——常开会把 `$TMPDIR` 灌满报文。
	///
	/// 判据只认「明确表示开」的写法：`0` / `off` / `false` / `no` / 空串
	/// 都算关，大小写和前后空格不影响。
	#[test]
	fn protocol_log_switch_defaults_to_off() {
		assert!(!parse_switch(None), "没设变量必须关");
		for off in ["", " ", "0", "off", "OFF", "false", "no", " No "] {
			assert!(!parse_switch(Some(off)), "{off:?} 应该算关");
		}
		for on in ["1", "on", "true", "yes", "DEBUG"] {
			assert!(parse_switch(Some(on)), "{on:?} 应该算开");
		}
	}

	/// 零窗口不参与统计，且累计量按窗口数算平均。
	///
	/// 服务端偶尔会发一个 `time_delta = 0` 的窗口（时钟精度不够），
	/// 记进去就是除零；几个字节的小窗口也不能单独当带宽用。
	#[test]
	fn bandwidth_accumulates_windows_and_ignores_empty_ones() {
		let net = NetStats::default();
		assert_eq!(net.kbps(), None, "还没有样本时应当返回 None");

		net.add_window(1000, 10); // 1000 字节 / 10 ms = 800 kbps
		assert_eq!(net.kbps(), Some(800));

		net.add_window(0, 10);
		net.add_window(1000, 0);
		assert_eq!(net.kbps(), Some(800), "空窗口不该改变读数");

		net.add_window(1000, 10); // 合计 2000 字节 / 20 ms
		assert_eq!(net.kbps(), Some(800));

		net.reset();
		assert_eq!(net.kbps(), None, "reset 之后回到「没有样本」");
	}

	/// 每份 `NetStats` 各记各的。
	///
	/// 早先这两项是进程级静态量，两个 RDP 标签页会互相清零、读数串号；
	/// 这条用例钉住「按会话隔离」这个性质。
	#[test]
	fn bandwidth_counters_are_per_session() {
		let first = NetStats::default();
		let second = NetStats::default();
		first.add_window(1000, 10);
		assert_eq!(first.kbps(), Some(800));
		assert_eq!(second.kbps(), None);
	}

	/// 手写常量必须对得上头文件里的宏。
	///
	/// 这个值曾经被写成 0（= `PIXEL_FORMAT_NONE`），导致 PostConnect 的
	/// `gdi_init` 判成 UNKNOWN 而整条连接失败——真机上花了半轮才定位到，
	/// 所以钉在这里：算错了单元测试立刻红。
	#[test]
	fn pixel_format_matches_the_header() {
		// 按 vendor/dist/freerdp-macos-arm64/include/freerdp3/freerdp/codec/color.h：
		// (32 << 24) | (TYPE_ARGB = 1 << 16) | (0 << 12) | (8 << 8) | (8 << 4) | 8
		assert_eq!(PIXEL_FORMAT_XRGB32, 0x2001_0888);
		assert_ne!(
			PIXEL_FORMAT_XRGB32, 0x0000_0000,
			"0 是 PIXEL_FORMAT_NONE，会让 gdi_init 失败"
		);
	}

	/// 创建 / 销毁不崩溃、不泄漏（步骤 58 的验证标准）。
	///
	/// 这是纯内存操作，不联网：`freerdp_new` → `context_new` → `free`。
	/// 若生命周期顺序写错（先 free 实例再 free context 之类），这里会直接崩。
	#[test]
	fn create_and_drop_does_not_leak() {
		for _ in 0..32 {
			let client = RdpClient::new().expect("创建应成功");
			// 未连接时 latest_frame 应为 None
			assert!(client.latest_frame().is_none());
			assert!(!client.resized());
			// 未连接时应视为已断开（无 context 事件）
			drop(client);
		}
	}

	/// 造一张单色光标位图，宽高各 `size`，不透明。
	fn mono_bitmap(size: u16) -> CursorBitmap<'static> {
		// AND 全 0 → 完全不透明；XOR 全 1 → 全白。行尾按 2 字节对齐补齐。
		let stride = crate::cursor::row_bytes(size, 1);
		let len = stride * usize::from(size);
		let xor: &'static [u8] = Box::leak(vec![0xFFu8; len].into_boxed_slice());
		let and: &'static [u8] = Box::leak(vec![0x00u8; len].into_boxed_slice());
		CursorBitmap {
			width: size,
			height: size,
			hot_x: 0,
			hot_y: 0,
			xor_mask: xor,
			and_mask: and,
		}
	}

	/// 光标位图按服务端下标存取：形状切回来能取回原来那张。
	///
	/// 这正是「移出窗口边缘后光标不换回箭头」那个 bug 的修复点——
	/// 服务端对复用过的形状只发下标（`Pointer Cached Update`），不发位图。
	#[test]
	fn cached_cursor_round_trips_through_its_index() {
		let state = ClientState::new();
		let bitmap = mono_bitmap(2);
		store_cursor(&state, &bitmap, 1, Some(7));

		// 先切到别的形状（模拟移出边缘），再切回来
		store_cursor(&state, &mono_bitmap(4), 1, Some(9));
		let before = state.cursor_seq.load(std::sync::atomic::Ordering::Acquire);

		assert!(restore_cached_cursor(&state, 7), "下标 7 应当能取回");
		assert!(
			state.cursor_seq.load(std::sync::atomic::Ordering::Acquire) > before,
			"恢复形状必须递增序号，否则界面不会重画"
		);
		let guard = state.cursor.lock().expect("锁不应 poisoned");
		let sprite = guard.as_ref().expect("应当有光标");
		assert_eq!(
			(sprite.width, sprite.height),
			(2, 2),
			"应当取回下标 7 对应的 2x2，而不是下标 9 的 4x4"
		);
	}

	/// 缓存里没有的下标不能瞎猜，保持原形状。
	#[test]
	fn unknown_cursor_index_keeps_the_current_shape() {
		let state = ClientState::new();
		store_cursor(&state, &mono_bitmap(2), 1, Some(3));

		let before = state.cursor_seq.load(std::sync::atomic::Ordering::Acquire);
		assert!(
			!restore_cached_cursor(&state, 999),
			"没见过的下标应返回 false"
		);
		assert_eq!(
			state.cursor_seq.load(std::sync::atomic::Ordering::Acquire),
			before,
			"取不到位图时不能递增序号"
		);
		let guard = state.cursor.lock().expect("锁不应 poisoned");
		assert_eq!(guard.as_ref().expect("应当仍有光标").width, 2);
	}

	/// 服务端要求隐藏光标：序号必须推进，`latest_cursor()` 才能把「隐藏」
	/// 当成一次状态变化交给界面；重复隐藏不再推进序号。
	#[test]
	fn hiding_the_cursor_bumps_the_sequence_once() {
		let state = ClientState::new();
		assert!(
			state.cursor.lock().expect("锁不应 poisoned").is_none(),
			"初始没有光标"
		);
		assert!(
			read_cursor(&state).is_none(),
			"还没收到过光标消息时 latest_cursor 应为 None"
		);

		store_cursor(&state, &mono_bitmap(2), 1, Some(1));
		let shown = read_cursor(&state).expect("应当有光标");
		assert!(shown.1.is_some(), "收到位图后应显示");

		hide_cursor(&state);
		let hidden = read_cursor(&state).expect("隐藏也是一次状态");
		assert!(hidden.1.is_none(), "隐藏后不再有位图");
		assert!(hidden.0 > shown.0, "隐藏必须推进序号");

		hide_cursor(&state);
		let again = read_cursor(&state).expect("仍是隐藏状态");
		assert_eq!(again.0, hidden.0, "本来就隐藏时不该重复推进序号");
	}

	/// 缓存满了要还能存新形状，不能因为占满就把后来的形状全丢掉。
	#[test]
	fn cursor_cache_evicts_instead_of_refusing() {
		let state = ClientState::new();
		for index in 0..=CURSOR_CACHE_MAX as u32 {
			store_cursor(&state, &mono_bitmap(2), 1, Some(index));
		}
		// 刚好塞满之后再来一个，必须还能放进去
		store_cursor(&state, &mono_bitmap(2), 1, Some(9999));
		assert!(restore_cached_cursor(&state, 9999));
	}

	/// 错误码分类：**带类别位**的真实值（FreeRDP 给的是 `0x0002xxxx`），
	/// 分类必须按低 16 位判。
	#[test]
	fn classifies_real_error_codes_with_class_bits() {
		// 实测连接失败时 freerdp_get_last_error 返回 0x00020001
		assert!(matches!(
			RdpClient::classify_connect_error(0x0002_0001, "x".to_string()),
			RdpError::Connect { .. }
		));
		assert!(matches!(
			RdpClient::classify_connect_error(0x0002_0014, "x".to_string()),
			RdpError::AuthRejected { .. }
		));
	}

	#[test]
	fn auth_errors_say_what_to_do() {
		let cases = [
			(0x0002_0014u32, "用户名或密码"),
			(0x0002_0012, "被禁用"),
			(0x0002_0013, "修改密码"),
			(0x0002_0018, "锁定"),
			(0x0002_001A, "远程桌面登录权限"),
			(0x0002_001E, "CredSSP"),
		];
		for (code, keyword) in cases {
			let error = RdpClient::classify_connect_error(code, String::new());
			let text = error.to_string();
			assert!(
				text.contains(keyword),
				"错误码 0x{code:08X} 的文案应包含「{keyword}」，实际：{text}"
			);
		}
	}

	/// CredSSP 谈崩时 FreeRDP 只给「安全层协商失败」这种笼统码，
	/// 文案里必须点到加密 oracle 策略这条最常见的坑，否则用户无从下手。
	#[test]
	fn security_negotiation_error_mentions_credssp() {
		let error =
			RdpClient::classify_connect_error(0x0002_000C, "SEC_E_ALGORITHM_MISMATCH".to_string());
		let text = error.to_string();
		assert!(text.contains("加密 oracle"), "实际：{text}");
		assert!(
			text.contains("SEC_E_ALGORITHM_MISMATCH"),
			"原始信息要保留：{text}"
		);
	}

	#[test]
	fn tcp_failure_suggests_port_and_firewall() {
		let text = RdpClient::classify_connect_error(0x0002_0006, "connect failed".to_string())
			.to_string();
		assert!(text.contains("端口"), "实际：{text}");
	}

	/// 回调必须真的挂在 `freerdp` 实例上——删掉注册就等于「不校验」，
	/// 而这种删除不会有任何编译错误。
	#[test]
	fn certificate_callbacks_are_registered() {
		let client = RdpClient::new().expect("创建实例失败");
		// SAFETY: instance 由 RdpClient 持有且非空。
		unsafe {
			assert!(
				(*client.instance).VerifyCertificateEx.is_some(),
				"未知证书回调没注册，证书将不被校验"
			);
			assert!(
				(*client.instance).VerifyChangedCertificateEx.is_some(),
				"证书变更回调没注册"
			);
		}
	}

	/// 走一遍 trampoline 的真实路径：instance → context 扩展内存 → guard。
	///
	/// 纯函数单测覆盖不到这段指针搬运，而它正是最容易写错的地方
	/// （扩展内存偏移、空指针判断）。
	#[test]
	fn trampoline_accepts_first_sight_and_rejects_changed() {
		let client = RdpClient::new().expect("创建实例失败");
		let host = c"10.0.0.9";
		let fingerprint = c"aa:bb:cc:dd";
		let call = |expected: Option<&str>| {
			client.trust_certificate(expected);
			// SAFETY: instance 有效；三个可为 NULL 的字段传空。
			unsafe {
				verify_certificate_trampoline(
					client.instance,
					host.as_ptr(),
					3389,
					std::ptr::null(),
					std::ptr::null(),
					std::ptr::null(),
					fingerprint.as_ptr(),
					0,
				)
			}
		};

		assert_eq!(call(None), 2, "首连应接受（2 = 仅本次会话）");
		// 首连的观察结果会被上层取走，不取会留在槽里，这里手动清一次
		let _ = client.certificate_observation();

		assert_eq!(
			call(Some("aabbccdd")),
			2,
			"规范化后一致（冒号/大小写不同）应接受"
		);
		let _ = client.certificate_observation();

		assert_eq!(call(Some("deadbeef")), 0, "指纹变了必须拒绝");
		let seen = client.certificate_observation().expect("应有观察结果");
		assert!(matches!(
			seen.verdict,
			crate::certificate::Verdict::Changed { .. }
		));
	}

	/// 抗锯齿：FreeRDP 若改传 PEM（`VERIFY_CERT_FLAG_FP_IS_PEM`），
	/// 拿 PEM 文本当指纹比对必然失配。宁可明确拒绝，也不能悄悄放行。
	#[test]
	fn trampoline_rejects_pem_payload() {
		let client = RdpClient::new().expect("创建实例失败");
		let host = c"10.0.0.9";
		let pem = c"-----BEGIN CERTIFICATE-----";
		// SAFETY: 同上。
		let rc = unsafe {
			verify_certificate_trampoline(
				client.instance,
				host.as_ptr(),
				3389,
				std::ptr::null(),
				std::ptr::null(),
				std::ptr::null(),
				pem.as_ptr(),
				0x200,
			)
		};
		assert_eq!(rc, 0, "PEM 载荷必须拒绝");
	}

	/// 输入唤醒事件：初始无信号、wake 后立刻唤醒等待、reset 后回到无信号。
	#[test]
	fn input_waker_wakes_wait_and_resets() {
		let waker = InputWaker::new().expect("创建唤醒事件失败");
		let handle = waker.raw();
		// SAFETY: handle 有效且只等它一个。
		let initial = unsafe { ffi::WaitForMultipleObjects(1, &handle, 0, 0) };
		assert_eq!(initial, WAIT_TIMEOUT, "刚创建时不应有信号");

		waker.wake();
		// SAFETY: 同上，超时给足 1 秒避免慢机器误报。
		let woken = unsafe { ffi::WaitForMultipleObjects(1, &handle, 0, 1000) };
		assert_eq!(woken, 0, "wake 后等待应立即返回");

		waker.reset();
		// SAFETY: 同上。
		let after = unsafe { ffi::WaitForMultipleObjects(1, &handle, 0, 0) };
		assert_eq!(after, WAIT_TIMEOUT, "手动复位后应回到无信号");
	}

	/// 空指纹同理：不能因为「都为空」就判定一致。
	#[test]
	fn trampoline_rejects_empty_fingerprint() {
		let client = RdpClient::new().expect("创建实例失败");
		let host = c"10.0.0.9";
		let empty = c"";
		client.trust_certificate(Some("aabbccdd"));
		// SAFETY: 同上。
		let rc = unsafe {
			verify_certificate_trampoline(
				client.instance,
				host.as_ptr(),
				3389,
				std::ptr::null(),
				std::ptr::null(),
				std::ptr::null(),
				empty.as_ptr(),
				0,
			)
		};
		assert_eq!(rc, 0, "空指纹必须拒绝");
	}
}
