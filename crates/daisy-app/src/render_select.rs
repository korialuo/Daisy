//! 渲染后端选择：默认 wgpu；Windows 虚拟机里 wgpu 只有软件适配器时改用 glow（OpenGL）。
//!
//! ## 背景
//!
//! Apple Silicon 上的 Windows 虚拟机（Parallels / VMware）只提供 DirectX 11
//! 与硬件 OpenGL，不提供 wgpu 需要的 DX12 / Vulkan 硬件适配器。wgpu 在 DX12
//! 上只能落到 `Microsoft Basic Render Driver`（WARP，软件光栅化）——整窗
//! 渲染全在 CPU 上做，4 核虚拟机 CPU 很容易被烧到 80-90%。
//!
//! eframe 的 `glow` 后端走 WGL 硬件 OpenGL（Parallels 支持到 4.3，VMware
//! 4.1），正好能用上虚拟显卡。所以启动前做一次探测：
//!
//! 1. 先看 wgpu 能否枚举到硬件适配器（原生 Windows 显卡有 DX12/Vulkan → 继续用 wgpu）；
//! 2. wgpu 只有软件适配器时，建一个隐藏窗口探测硬件 OpenGL：
//!    版本 ≥ 2.0 且不是 GDI Generic / llvmpipe 这类软件实现 → 切 glow；
//! 3. 都不可行时留在 wgpu 软件渲染，由 [`crate::display_refresh`] 的降档兜底。
//!
//! 环境变量 `DAISY_RENDERER=glow|wgpu` 可强制指定后端（跳过自动探测），
//! 方便在真机上对照排查。

use crate::display_refresh;

/// 最终使用的渲染后端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
	/// wgpu（DX12 / Vulkan / Metal）。
	Wgpu,
	/// eframe glow（OpenGL）。
	Glow,
}

impl Choice {
	/// 日志里展示的名字。
	#[must_use]
	pub fn label(self) -> &'static str {
		match self {
			Self::Wgpu => "wgpu",
			Self::Glow => "glow（OpenGL）",
		}
	}
}

/// 探测到的 OpenGL 信息。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlInfo {
	/// 主版本号。
	pub major: u32,
	/// 次版本号。
	pub minor: u32,
	/// `GL_RENDERER` 字符串。
	pub renderer: String,
}

/// 选择渲染后端（含环境变量覆盖）。
#[must_use]
pub fn choose_renderer() -> Choice {
	if let Some(choice) = std::env::var("DAISY_RENDERER")
		.ok()
		.as_deref()
		.and_then(parse_renderer_override)
	{
		tracing::info!(
			"[渲染] 环境变量 DAISY_RENDERER 指定后端：{}",
			choice.label()
		);
		if matches!(choice, Choice::Glow) {
			// 显式切 glow 不是软件降档场景，把降档标志复位
			display_refresh::set_software_renderer(false);
		}
		return choice;
	}
	choose_renderer_auto()
}

/// 解析 `DAISY_RENDERER` 的取值（大小写不敏感；认不出的值忽略）。
fn parse_renderer_override(value: &str) -> Option<Choice> {
	match value.trim().to_ascii_lowercase().as_str() {
		"glow" | "gl" | "opengl" => Some(Choice::Glow),
		"wgpu" => Some(Choice::Wgpu),
		_ => None,
	}
}

#[cfg(not(target_os = "windows"))]
fn choose_renderer_auto() -> Choice {
	Choice::Wgpu
}

#[cfg(target_os = "windows")]
fn choose_renderer_auto() -> Choice {
	match wgpu_has_hardware_adapter() {
		Some(true) => {
			tracing::info!("[渲染] wgpu 检测到硬件适配器，使用 wgpu");
			return Choice::Wgpu;
		},
		Some(false) => {
			tracing::info!("[渲染] wgpu 只有软件适配器（WARP），继续探测硬件 OpenGL");
		},
		None => {
			tracing::warn!("[渲染] 无法枚举 wgpu 适配器，继续探测硬件 OpenGL");
		},
	}
	match probe_opengl() {
		Some(gl) if gl.major >= 2 && !is_software_gl_renderer(&gl.renderer) => {
			tracing::info!(
				"[渲染] 检测到硬件 OpenGL {}.{}（{}），改用 glow 后端",
				gl.major,
				gl.minor,
				gl.renderer
			);
			display_refresh::set_software_renderer(false);
			Choice::Glow
		},
		Some(gl) => {
			tracing::warn!(
				"[渲染] OpenGL {}.{}（{}）不可用于 glow，继续 wgpu 软件渲染（帧率降档）",
				gl.major,
				gl.minor,
				gl.renderer
			);
			Choice::Wgpu
		},
		None => {
			tracing::warn!("[渲染] 无法创建 OpenGL 上下文，继续 wgpu 软件渲染（帧率降档）");
			Choice::Wgpu
		},
	}
}

/// wgpu 能否枚举到硬件适配器（`Some(true/false)`）；枚举本身失败返回 `None`。
#[cfg(target_os = "windows")]
fn wgpu_has_hardware_adapter() -> Option<bool> {
	use eframe::wgpu;

	let backends =
		wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY | wgpu::Backends::GL);
	let descriptor = wgpu::InstanceDescriptor {
		backends,
		flags: wgpu::InstanceFlags::from_build_config().with_env(),
		backend_options: wgpu::BackendOptions::from_env_or_default(),
		memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
		display: None,
	};
	let instance = wgpu::Instance::new(descriptor);
	let adapters = block_on_ready(instance.enumerate_adapters(backends))?;
	for adapter in &adapters {
		let info = adapter.get_info();
		tracing::debug!(
			"[渲染] wgpu 探测到适配器：{}（backend={:?}, device_type={:?}）",
			info.name,
			info.backend,
			info.device_type
		);
	}
	Some(adapters.iter().any(|adapter| {
		let info = adapter.get_info();
		is_hardware_adapters(info.device_type, &info.name)
	}))
}

/// 原生后端的 `enumerate_adapters` 第一次 poll 就就绪；若真挂起则按「无从判断」返回 `None`。
#[cfg(target_os = "windows")]
fn block_on_ready<F: std::future::Future>(future: F) -> Option<F::Output> {
	use std::task::{Context, Poll, Waker};

	let mut future = std::pin::pin!(future);
	let waker = Waker::noop();
	let mut cx = Context::from_waker(waker);
	match future.as_mut().poll(&mut cx) {
		Poll::Ready(value) => Some(value),
		Poll::Pending => None,
	}
}

/// 适配器是否算硬件加速（名字不像软件光栅化，且类型不是 CPU）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn is_hardware_adapters(device_type: eframe::wgpu::DeviceType, name: &str) -> bool {
	use eframe::wgpu::DeviceType;

	matches!(
		device_type,
		DeviceType::DiscreteGpu | DeviceType::IntegratedGpu | DeviceType::VirtualGpu
	) && !display_refresh::is_software_adapter_name(name)
}

/// OpenGL 的 `GL_RENDERER` 是否像软件实现（这种不能切 glow）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn is_software_gl_renderer(renderer: &str) -> bool {
	let lower = renderer.to_ascii_lowercase();
	lower.contains("gdi generic") || display_refresh::is_software_adapter_name(renderer)
}

/// 从 `"4.3.0 ..."` 这类版本串里取 `(主, 次)`。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn parse_gl_version(version: &str) -> Option<(u32, u32)> {
	let mut parts = version
		.split(|c: char| !c.is_ascii_digit())
		.filter(|part| !part.is_empty());
	let major = parts.next()?.parse().ok()?;
	let minor = parts.next()?.parse().ok()?;
	Some((major, minor))
}

/// 建一个隐藏窗口、创建 WGL 上下文，读出 OpenGL 版本与 `GL_RENDERER`。
///
/// 任何一步失败都返回 `None`（不会影响后续启动，只会留在 wgpu 软件渲染）。
/// 隐藏探测窗口的消息处理：默认处理即可。
#[cfg(target_os = "windows")]
unsafe extern "system" fn probe_wnd_proc(
	hwnd: windows::Win32::Foundation::HWND,
	msg: u32,
	wparam: windows::Win32::Foundation::WPARAM,
	lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
	// SAFETY: 直接转发给系统默认窗口过程。
	unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(target_os = "windows")]
fn probe_opengl() -> Option<GlInfo> {
	use windows::Win32::Foundation::{HINSTANCE, HWND};
	use windows::Win32::System::LibraryLoader::GetModuleHandleW;
	use windows::Win32::UI::WindowsAndMessaging::{
		CS_OWNDC, CreateWindowExW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW,
		WS_OVERLAPPEDWINDOW,
	};
	use windows::core::w;

	// SAFETY: 只在本线程（主线程、事件循环之前）创建并销毁一个隐藏窗口和临时
	// WGL 上下文；每一步都检查返回值并在失败路径上按相反顺序清理。
	unsafe {
		let module = GetModuleHandleW(None).ok()?;
		let hinstance = HINSTANCE(module.0);
		let class_name = w!("DaisyGLProbe");

		let mut wc: WNDCLASSW = std::mem::zeroed();
		wc.style = CS_OWNDC;
		wc.lpfnWndProc = Some(probe_wnd_proc);
		wc.hInstance = hinstance;
		wc.lpszClassName = class_name;
		// 重复注册（理论上不会）返回 0 也不致命，CreateWindowExW 会给出结论
		let _ = RegisterClassW(&wc);

		let hwnd: HWND = CreateWindowExW(
			WINDOW_EX_STYLE(0),
			class_name,
			w!(""),
			WS_OVERLAPPEDWINDOW,
			0,
			0,
			64,
			64,
			None,
			None,
			Some(hinstance),
			None,
		)
		.ok()?;

		let result = probe_opengl_on_window(hwnd);
		let _ = DestroyWindow(hwnd);
		result
	}
}

/// 在给定窗口上创建临时 WGL 上下文并读取 OpenGL 信息（供 [`probe_opengl`] 调用）。
#[cfg(target_os = "windows")]
unsafe fn probe_opengl_on_window(hwnd: windows::Win32::Foundation::HWND) -> Option<GlInfo> {
	use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC};
	use windows::Win32::Graphics::OpenGL::{
		ChoosePixelFormat, HGLRC, PFD_DOUBLEBUFFER, PFD_DRAW_TO_WINDOW, PFD_FLAGS,
		PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR, SetPixelFormat, wglCreateContext,
		wglDeleteContext, wglMakeCurrent,
	};

	// SAFETY: hwnd 由调用方创建且此时仍有效；HDC / HGLRC 的创建与释放一一配对。
	unsafe {
		let hdc = GetDC(Some(hwnd));
		if hdc.0.is_null() {
			return None;
		}

		let pfd = PIXELFORMATDESCRIPTOR {
			nSize: u16::try_from(std::mem::size_of::<PIXELFORMATDESCRIPTOR>()).ok()?,
			nVersion: 1,
			dwFlags: PFD_FLAGS(PFD_DRAW_TO_WINDOW.0 | PFD_SUPPORT_OPENGL.0 | PFD_DOUBLEBUFFER.0),
			iPixelType: PFD_TYPE_RGBA,
			cColorBits: 32,
			cDepthBits: 24,
			iLayerType: 0,
			..std::mem::zeroed()
		};
		let format = ChoosePixelFormat(hdc, &pfd);
		if format == 0 {
			ReleaseDC(Some(hwnd), hdc);
			return None;
		}
		if SetPixelFormat(hdc, format, &pfd).is_err() {
			ReleaseDC(Some(hwnd), hdc);
			return None;
		}
		let context: HGLRC = match wglCreateContext(hdc) {
			Ok(context) => context,
			Err(_) => {
				ReleaseDC(Some(hwnd), hdc);
				return None;
			},
		};
		if wglMakeCurrent(hdc, context).is_err() {
			let _ = wglDeleteContext(context);
			ReleaseDC(Some(hwnd), hdc);
			return None;
		}

		let info = read_gl_info();

		// 解绑并释放临时上下文
		let _ = wglMakeCurrent(hdc, HGLRC(std::ptr::null_mut()));
		let _ = wglDeleteContext(context);
		ReleaseDC(Some(hwnd), hdc);
		info
	}
}

/// 当前上下文下读出 OpenGL 版本与 `GL_RENDERER`。
#[cfg(target_os = "windows")]
unsafe fn read_gl_info() -> Option<GlInfo> {
	use std::ffi::CStr;
	use windows::Win32::Graphics::OpenGL::{GL_RENDERER, GL_VERSION, glGetString};

	// SAFETY: 调用前已 wglMakeCurrent；glGetString 返回驱动拥有的静态字符串。
	unsafe {
		let version_ptr = glGetString(GL_VERSION);
		if version_ptr.is_null() {
			return None;
		}
		let version = CStr::from_ptr(version_ptr.cast::<std::ffi::c_char>())
			.to_string_lossy()
			.into_owned();
		let (major, minor) = parse_gl_version(&version)?;

		let renderer_ptr = glGetString(GL_RENDERER);
		let renderer = if renderer_ptr.is_null() {
			"未知".to_string()
		} else {
			CStr::from_ptr(renderer_ptr.cast::<std::ffi::c_char>())
				.to_string_lossy()
				.into_owned()
		};
		Some(GlInfo {
			major,
			minor,
			renderer,
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn env_override_accepts_known_names() {
		assert_eq!(parse_renderer_override("glow"), Some(Choice::Glow));
		assert_eq!(parse_renderer_override(" GL "), Some(Choice::Glow));
		assert_eq!(parse_renderer_override("OpenGL"), Some(Choice::Glow));
		assert_eq!(parse_renderer_override("WGPU"), Some(Choice::Wgpu));
		assert_eq!(parse_renderer_override("vulkan"), None);
		assert_eq!(parse_renderer_override(""), None);
	}

	#[test]
	fn gl_version_parsing() {
		assert_eq!(parse_gl_version("4.3.0 NVIDIA 123.45"), Some((4, 3)));
		assert_eq!(parse_gl_version("2.1"), Some((2, 1)));
		assert_eq!(parse_gl_version("1.1"), Some((1, 1)));
		assert_eq!(parse_gl_version("OpenGL ES 3.2"), Some((3, 2)));
		assert_eq!(parse_gl_version("garbage"), None);
	}

	#[test]
	fn software_opengl_renderers_are_rejected() {
		assert!(is_software_gl_renderer("GDI Generic"));
		assert!(is_software_gl_renderer("llvmpipe (LLVM 17, 128 bits)"));
		assert!(is_software_gl_renderer("Microsoft Basic Render Driver"));
		assert!(!is_software_gl_renderer("Parallels OpenGL Driver"));
		assert!(!is_software_gl_renderer("AMD Radeon RX 7600M"));
	}

	#[cfg(not(target_os = "windows"))]
	#[test]
	fn hardware_adapter_classification() {
		use eframe::wgpu::DeviceType;
		assert!(is_hardware_adapters(DeviceType::DiscreteGpu, "Apple M4"));
		assert!(is_hardware_adapters(
			DeviceType::IntegratedGpu,
			"Intel Iris"
		));
		assert!(is_hardware_adapters(
			DeviceType::VirtualGpu,
			"Parallels Display Adapter"
		));
		assert!(!is_hardware_adapters(DeviceType::Cpu, "CPU"));
		assert!(!is_hardware_adapters(
			DeviceType::Cpu,
			"Microsoft Basic Render Driver"
		));
	}
}
