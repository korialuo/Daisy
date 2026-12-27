//! 帧数据转换：FreeRDP 的 XRGB32 缓冲 → 紧凑 RGBA。
//!
//! 这一层**不碰 egui**——`daisy-rdp` 是协议层，纹理上传由 `daisy-app` 做。
//! 分开的好处是转换逻辑（行宽处理、通道顺序、alpha 补齐）能单测，
//! 不必拉起窗口。
//!
//! ## 两个容易踩的点
//!
//! 1. **行宽不等于 `width × 4`**：FreeRDP 的 `gdi->stride` 常带对齐填充，
//!    按行拷贝时必须用 stride 定位、只取每行前 `width × 4` 字节。
//! 2. **像素格式名按内存字节序命名**：`XRGB32` 在内存里就是 `X, R, G, B`，
//!    所以 R 在下标 1、G 在 2、B 在 3，下标 0 那个字节丢弃。

use crate::freerdp::FrameBuffer;

/// 已转成紧凑 RGBA 的一帧。
///
/// 与 [`FrameBuffer`] 的区别：没有行尾填充，alpha 已补齐，
/// 可以直接交给 GPU 上传。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
	/// 宽度（像素）。
	pub width: u32,
	/// 高度（像素）。
	pub height: u32,
	/// 紧凑 RGBA 字节，长度 `width * height * 4`。
	pub pixels: Vec<u8>,
}

impl RgbaFrame {
	/// 一帧占用的字节数。
	#[must_use]
	pub fn byte_len(&self) -> usize {
		self.pixels.len()
	}
}

/// 把 XRGB32 帧转成紧凑 RGBA。
///
/// **数据不足时返回 `None`**：宁可这一帧不画（屏幕上还是上一帧），
/// 也不要画半张。之前是「截断补透明」，真机上看起来就是**画面被撕开**：
/// 上半是新的、下半直接黑掉——比丢一帧难看得多。
/// 行数据不足通常发生在分辨率刚变、`gdi` 缓冲正在重建的那一瞬。
#[must_use]
pub fn to_rgba(frame: &FrameBuffer) -> Option<RgbaFrame> {
	to_rgba_parts(frame.width, frame.height, frame.stride, &frame.data)
}

/// 同 [`to_rgba`]，但直接吃裸的 XRGB32 像素缓冲——调用方不必先把
/// [`FrameBuffer`] 克隆一份（大屏一帧 4-8 MB，每帧克隆一次纯属浪费）。
///
/// 按 32 位整数处理像素：XRGB32 小端内存序是 `[X, R, G, B]`，读成 `u32`
/// 右移 8 位再或上 `0xFF00_0000`，得到的正是 `[R, G, B, 255]`。
/// 比逐字节搬运少四分之三的读写指令。
#[must_use]
pub fn to_rgba_parts(width: u32, height: u32, stride: u32, data: &[u8]) -> Option<RgbaFrame> {
	let width_px = width as usize;
	let height_px = height as usize;
	let row_bytes = width_px * 4;
	let stride = stride as usize;

	if width_px == 0 || height_px == 0 {
		return Some(RgbaFrame {
			width,
			height,
			pixels: Vec::new(),
		});
	}
	// 整块数据不够就整帧作废（不要分段画）
	let needed = stride
		.checked_mul(height_px - 1)
		.and_then(|head| head.checked_add(row_bytes))?;
	if stride < row_bytes || data.len() < needed {
		return None;
	}

	let mut pixels = vec![0u8; row_bytes * height_px];
	for y in 0..height_px {
		let src_start = y * stride;
		let src_row = &data[src_start..src_start + row_bytes];
		let dst_start = y * row_bytes;
		let dst_row = &mut pixels[dst_start..dst_start + row_bytes];

		// as_chunks 而不是 chunks_exact：长度在类型上已知，省掉边界检查
		for (src_px, dst_px) in src_row
			.as_chunks::<4>()
			.0
			.iter()
			.zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
		{
			let value = u32::from_le_bytes(*src_px);
			*dst_px = (0xFF00_0000 | (value >> 8)).to_le_bytes();
		}
	}

	Some(RgbaFrame {
		width,
		height,
		pixels,
	})
}

/// 像素矩形（左上角 + 宽高，单位像素；右/下为开区间）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
	/// 左上角 x。
	pub x: u32,
	/// 左上角 y。
	pub y: u32,
	/// 宽度。
	pub w: u32,
	/// 高度。
	pub h: u32,
}

impl PixelRect {
	/// 整屏矩形。
	#[must_use]
	pub const fn full(width: u32, height: u32) -> Self {
		Self {
			x: 0,
			y: 0,
			w: width,
			h: height,
		}
	}

	/// 是否为空（宽或高为 0）。
	#[must_use]
	pub const fn is_empty(self) -> bool {
		self.w == 0 || self.h == 0
	}

	/// 是否覆盖整屏。
	#[must_use]
	pub const fn covers(self, width: u32, height: u32) -> bool {
		self.x == 0 && self.y == 0 && self.w == width && self.h == height
	}

	/// 包围盒并集（整屏累加脏区用）。
	#[must_use]
	pub fn union(self, other: Self) -> Self {
		if self.is_empty() {
			return other;
		}
		if other.is_empty() {
			return self;
		}
		let x0 = self.x.min(other.x);
		let y0 = self.y.min(other.y);
		let x1 = self
			.x
			.saturating_add(self.w)
			.max(other.x.saturating_add(other.w));
		let y1 = self
			.y
			.saturating_add(self.h)
			.max(other.y.saturating_add(other.h));
		Self {
			x: x0,
			y: y0,
			w: x1 - x0,
			h: y1 - y0,
		}
	}

	/// 与 `width × height` 的桌面求交，越界部分裁掉。
	#[must_use]
	pub fn clamp_to(self, width: u32, height: u32) -> Self {
		let x0 = self.x.min(width);
		let y0 = self.y.min(height);
		let x1 = self.x.saturating_add(self.w).min(width);
		let y1 = self.y.saturating_add(self.h).min(height);
		Self {
			x: x0,
			y: y0,
			w: x1.saturating_sub(x0),
			h: y1.saturating_sub(y0),
		}
	}
}

/// 一次画面更新：整屏或脏矩形。
///
/// 以前每帧都转换/上传整屏（1800×1382 约 10 MB）；远端通常只改一小块
/// （光标闪烁、打字、滚动条），按脏矩形更新能把这一块的开销降到几百分之一。
pub struct FrameUpdate {
	/// 帧序号（每次真正有画面变化的 `EndPaint` 递增）。
	pub seq: u64,
	/// 整个桌面的宽（纹理尺寸）。
	pub width: u32,
	/// 整个桌面的高。
	pub height: u32,
	/// 本次更新的区域（相对整个桌面，像素）。
	pub rect: PixelRect,
	/// 是否覆盖整屏：UI 要重建/整张 `set` 纹理，而不是 `set_partial`。
	pub full: bool,
	/// 紧凑的预乘 RGBA 像素，长度 `rect.w * rect.h`。
	///
	/// 每像素一个小端 `u32`，内存字节序为 `[R, G, B, A]`（A 恒为 255）——
	/// 与 `egui::Color32` 的布局一致，可直接零拷贝当 `Vec<Color32>` 用。
	pub pixels: Vec<u32>,
}

/// 把 XRGB32 缓冲中指定矩形转成预乘 RGBA 的 `u32` 数组。
///
/// 源格式与 [`to_rgba_parts`] 相同（每像素 `[X, R, G, B]`，按行 stride 定位）。
/// 返回 `None` 表示缓冲不完整（分辨率刚变的那一瞬）——调用方应整帧跳过，
/// 不能画半张。
#[must_use]
pub fn to_rgba_u32_rect(
	width: u32,
	height: u32,
	stride: u32,
	data: &[u8],
	rect: PixelRect,
) -> Option<Vec<u32>> {
	let width_px = width as usize;
	let height_px = height as usize;
	let stride = stride as usize;
	if width_px == 0 || height_px == 0 {
		return Some(Vec::new());
	}
	let row_bytes = width_px.checked_mul(4)?;
	let needed = stride
		.checked_mul(height_px - 1)
		.and_then(|head| head.checked_add(row_bytes))?;
	if stride < row_bytes || data.len() < needed {
		return None;
	}
	let rect = rect.clamp_to(width, height);
	if rect.is_empty() {
		return Some(Vec::new());
	}
	let w = rect.w as usize;
	let h = rect.h as usize;
	let x_bytes = rect.x as usize * 4;
	let rect_row_bytes = w * 4;
	if x_bytes + rect_row_bytes > stride {
		return None;
	}
	let mut out = vec![0u32; w * h];
	for y in 0..h {
		let src_start = (rect.y as usize + y) * stride + x_bytes;
		let src_row = &data[src_start..src_start + rect_row_bytes];
		let dst_row = &mut out[y * w..(y + 1) * w];
		for (src_px, dst_px) in src_row.as_chunks::<4>().0.iter().zip(dst_row.iter_mut()) {
			// XRGB32 → [R, G, B, 255]：右移 8 位丢掉 X，或上不透明 alpha。
			*dst_px = (u32::from_le_bytes(*src_px) >> 8) | 0xFF00_0000;
		}
	}
	Some(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 造一个 2×2 的 XRGB32 帧，`stride` 可指定以模拟行尾填充。
	fn frame_with_stride(stride: u32) -> FrameBuffer {
		// 像素依次为 红、绿、蓝、白（X 字节填 0xAA 以确认它被丢弃）
		let rows: [[u8; 8]; 2] = [
			[0xAA, 255, 0, 0, 0xAA, 0, 255, 0],
			[0xAA, 0, 0, 255, 0xAA, 255, 255, 255],
		];
		let mut data = Vec::new();
		for row in rows {
			data.extend_from_slice(&row);
			// 补到 stride
			data.resize(data.len() + (stride as usize - 8), 0xEE);
		}
		FrameBuffer {
			width: 2,
			height: 2,
			stride,
			data,
		}
	}

	#[test]
	fn converts_channels_in_memory_order() {
		let rgba = to_rgba(&frame_with_stride(8)).expect("完整帧应能转换");

		assert_eq!(rgba.width, 2);
		assert_eq!(rgba.height, 2);
		assert_eq!(rgba.byte_len(), 2 * 2 * 4);

		// 红
		assert_eq!(&rgba.pixels[0..4], &[255, 0, 0, 255]);
		// 绿
		assert_eq!(&rgba.pixels[4..8], &[0, 255, 0, 255]);
		// 蓝
		assert_eq!(&rgba.pixels[8..12], &[0, 0, 255, 255]);
		// 白
		assert_eq!(&rgba.pixels[12..16], &[255, 255, 255, 255]);
	}

	#[test]
	fn drops_the_padding_x_byte() {
		let rgba = to_rgba(&frame_with_stride(8)).expect("完整帧应能转换");
		// X 字节是 0xAA，若被当成某个通道就会出现在结果里
		assert!(
			!rgba
				.pixels
				.as_chunks::<4>()
				.0
				.iter()
				.any(|px| px[0..3].contains(&0xAA)),
			"X 字节不应进入 RGB 任一通道"
		);
	}

	#[test]
	fn handles_stride_larger_than_row() {
		// 行尾 5 字节填充：如果按 stride 当行宽用，第二行就会整体错位
		let rgba = to_rgba(&frame_with_stride(13)).expect("带填充的完整帧应能转换");

		assert_eq!(rgba.byte_len(), 16, "输出必须是紧凑的");
		assert_eq!(&rgba.pixels[0..4], &[255, 0, 0, 255], "首行首像素");
		assert_eq!(&rgba.pixels[8..12], &[0, 0, 255, 255], "次行首像素应是蓝");
	}

	#[test]
	fn alpha_is_opaque_everywhere() {
		let rgba = to_rgba(&frame_with_stride(8)).expect("完整帧应能转换");
		assert!(
			rgba.pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
			"桌面画面不该有透明像素"
		);
	}

	#[test]
	fn short_frame_is_dropped_instead_of_drawn_half() {
		// 只有一行数据却声称两行：整帧作废，调用方保留上一帧
		let frame = FrameBuffer {
			width: 2,
			height: 2,
			stride: 8,
			data: vec![0; 8],
		};
		assert!(to_rgba(&frame).is_none(), "数据不足时不该画半张画面");
	}

	#[test]
	fn stride_smaller_than_row_is_rejected() {
		// stride 比一行还短：按它取行会读到别的行，画面会错位
		let frame = FrameBuffer {
			width: 4,
			height: 2,
			stride: 8,
			data: vec![0; 32],
		};
		assert!(to_rgba(&frame).is_none(), "stride < width*4 必须拒绝");
	}

	#[test]
	fn zero_sized_frame_is_empty() {
		let frame = FrameBuffer {
			width: 0,
			height: 0,
			stride: 0,
			data: Vec::new(),
		};
		let rgba = to_rgba(&frame).expect("零尺寸帧不该被当成畸形");
		assert!(rgba.pixels.is_empty());
	}

	/// 矩形脏区转换：只动矩形内的像素，行首/行尾偏移按 stride 对齐。
	#[test]
	fn rect_conversion_only_touches_the_rectangle() {
		let (w, h) = (4u32, 4u32);
		let stride = 4 * 4 + 8; // 带行尾填充
		let mut data = vec![0u8; stride as usize * h as usize];
		// 填充像素 [X=0, R=y, G=x, B=7]
		for y in 0..h as usize {
			for x in 0..w as usize {
				let i = y * stride as usize + x * 4;
				data[i] = 0;
				data[i + 1] = y as u8;
				data[i + 2] = x as u8;
				data[i + 3] = 7;
			}
		}
		let rect = PixelRect {
			x: 1,
			y: 2,
			w: 2,
			h: 2,
		};
		let pixels = to_rgba_u32_rect(w, h, stride, &data, rect).expect("完整缓冲应能转换");
		assert_eq!(pixels.len(), 4);
		// 期望内存字节 [R=2, G=1, B=7, A=255]
		let px = |r: u8, g: u8| u32::from_le_bytes([r, g, 7, 255]);
		assert_eq!(pixels[0], px(2, 1));
		assert_eq!(pixels[1], px(2, 2));
		assert_eq!(pixels[2], px(3, 1));
		assert_eq!(pixels[3], px(3, 2));
	}

	/// 越界矩形裁剪到桌面内；完全在桌面外返回空。
	#[test]
	fn rect_is_clamped_to_desktop() {
		let full = PixelRect::full(10, 8);
		assert!(full.covers(10, 8));
		assert!(!full.covers(11, 8));
		let out = PixelRect {
			x: 8,
			y: 6,
			w: 20,
			h: 20,
		}
		.clamp_to(10, 8);
		assert_eq!(
			out,
			PixelRect {
				x: 8,
				y: 6,
				w: 2,
				h: 2
			}
		);
		let outside = PixelRect {
			x: 50,
			y: 50,
			w: 10,
			h: 10,
		}
		.clamp_to(10, 8);
		assert!(outside.is_empty());
		// 并集是包围盒
		let a = PixelRect {
			x: 2,
			y: 2,
			w: 3,
			h: 3,
		};
		let b = PixelRect {
			x: 8,
			y: 1,
			w: 2,
			h: 2,
		};
		assert_eq!(
			a.union(b),
			PixelRect {
				x: 2,
				y: 1,
				w: 8,
				h: 4
			}
		);
		assert_eq!(
			a.union(PixelRect {
				x: 0,
				y: 0,
				w: 0,
				h: 0
			}),
			a
		);
	}

	/// 缓冲不完整时拒绝转换（不能把撕裂的半张画面推上去）。
	#[test]
	fn rect_conversion_rejects_short_buffer() {
		let rect = PixelRect::full(4, 4);
		assert!(to_rgba_u32_rect(4, 4, 16, &[0u8; 10], rect).is_none());
		// stride 小于行宽也要拒绝
		assert!(to_rgba_u32_rect(4, 4, 8, &[0u8; 8 * 4], rect).is_none());
	}
}
