//! 系统字体清单。
//!
//! 设置里要能选「终端字体」，选项得有东西可选——这里把系统装了的字体扫一遍，
//! 拿到 family 名、文件路径与 `ttc` 内的序号。
//!
//! ## 为什么只读表头
//!
//! macOS 的 `/System/Library/Fonts` 有 560MB 以上，单个 `AppleSDGothicNeo.ttc`
//! 就 53MB。为了拿一个家族名把每个文件整读一遍，启动会卡好几秒。
//!
//! sfnt 的表目录在文件开头，`name` 与 `post` 两张表都只有几十到几百字节，
//! 所以这里按「表目录 → 只 seek 读那几张表」走。判「这个字体能不能用」还要读
//! `cmap`（几十 KB，比整份文件小两三个数量级），见 [`has_unicode_cmap`]。
//!
//! ## 扫哪些目录
//!
//! 各平台的目录集中在 [`font_dirs`]。两处容易走偏的地方写在
//! [`windows_font_dirs`] 与 [`macos_asset_font_dirs`] 的注释里：Windows 不能
//! 递归组件存储（`WinSxS` 全是副本），macOS 必须额外扫资产包（苹方在那里面）。
//!
//! ## 等宽怎么判
//!
//! 只看 `post` 表的 `isFixedPitch`（表头偏移 12..16）。它由字体作者声明，
//! 主流等宽字体（Hack / Menlo / Courier New / Consolas）都标了 1。
//! 漏标的会被归到「非等宽」——那只是排序靠后，仍然可选，最终还有一道实测兜底
//! （见 [`crate::fonts::install_fonts`] 的返回值）。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 一个可选字体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemFont {
	/// 家族名（`name` 表里的 Family，取不到时退回 Typographic Family）。
	pub family: String,
	/// 字体文件。
	pub path: PathBuf,
	/// 文件内的序号。`ttc` 里一个文件装多个字体，`ttf` 恒为 0。
	pub index: u32,
	/// 作者声明的等宽标记（或实测结果）。
	pub monospaced: bool,
	/// 是不是这个家族的正体（Regular / Book / Normal）。
	///
	/// 同一个家族常常拆成几个文件（`Courier New.ttf` 与 `Courier New Bold.ttf`），
	/// 去重时优先留正体，否则用户选的「Courier New」可能是粗体那份。
	pub regular: bool,
}

/// 系统字体全表（惰性扫描，进程内只扫一次）。
#[must_use]
pub fn all() -> &'static [SystemFont] {
	static CACHE: OnceLock<Vec<SystemFont>> = OnceLock::new();
	CACHE.get_or_init(scan_all)
}

/// 按家族名找字体。找不到返回 `None`，调用方回退到内置字体。
#[must_use]
pub fn find(family: &str) -> Option<&'static SystemFont> {
	all().iter().find(|font| font.family == family)
}

/// 只留下「家族名能被当前界面字体完整显示」的字体。
///
/// macOS 上有一批字体在 `name` 表里**只有本地化名、没有英文名**，取出来就是
/// 阿拉伯文或天城文（`البيان`、`गुजराती एचटी`…）。界面字体没有那些字形，
/// 下拉里就是一连串方块，选了也没有意义。
///
/// 判据交给调用方传入：设置页用 egui 的 `has_glyphs`（跟实际渲染同一套字体），
/// 所以界面字体换了、字号变了，结果都跟着变，不会出现「代码里以为能显示、
/// 实际显示成方块」的偏差。
///
/// 抽成独立函数是为了能单测——它本身不依赖 egui。
#[must_use]
pub fn retain_displayable<'a>(
	fonts: impl IntoIterator<Item = &'a SystemFont>,
	mut can_display: impl FnMut(&str) -> bool,
) -> Vec<&'a SystemFont> {
	fonts
		.into_iter()
		.filter(|font| can_display(&font.family))
		.collect()
}

/// 扫描所有字体目录。
fn scan_all() -> Vec<SystemFont> {
	// family 作键去重：同一个家族在多个文件里出现时保留先扫到的
	let mut found: BTreeMap<String, SystemFont> = BTreeMap::new();
	// 被判定成图标/符号字体而丢掉的家族，只用来打日志
	let mut skipped: Vec<String> = Vec::new();

	for dir in font_dirs() {
		collect(&dir, 2, &mut found, &mut skipped);
	}

	if !skipped.is_empty() {
		// 一个 `.ttc` 里的装饰字面（Hoefler Text 的花体、 ornaments）也挂在正常
		// 家族名下，它们的 face 没文字字形不代表整个家族没留下——只报「家族最终
		// 不在表里」的那些，否则日志里会有一堆「跳过 Hoefler Text」的假警报
		skipped.retain(|family| !found.contains_key(family));
		skipped.sort_unstable();
		skipped.dedup();
	}

	if !skipped.is_empty() {
		// 这个名字列表故意留原文：Windows 上控制台读不了中文日志，
		// 排查「某个字体怎么不见了」时能靠 `findstr /C:Marlett` 直接命中
		tracing::info!(
			"跳过 {} 个没有 Unicode cmap 的图标字体：{}",
			skipped.len(),
			skipped.join(", ")
		);
	}

	let mut list: Vec<SystemFont> = found.into_values().collect();
	// 等宽排前面——终端字体基本只会在这批里选
	list.sort_by(|a, b| {
		b.monospaced
			.cmp(&a.monospaced)
			.then_with(|| a.family.to_lowercase().cmp(&b.family.to_lowercase()))
	});
	tracing::info!(
		"系统字体：共 {} 个（等宽 {} 个）",
		list.len(),
		list.iter().filter(|font| font.monospaced).count()
	);
	list
}

/// 递归收集目录里的字体。`depth` 是还能往下走几层。
fn collect(
	dir: &Path,
	depth: usize,
	out: &mut BTreeMap<String, SystemFont>,
	skipped: &mut Vec<String>,
) {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return;
	};

	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			if depth > 0 {
				collect(&path, depth - 1, out, skipped);
			}
			continue;
		}
		if !is_font_file(&path) {
			continue;
		}

		for face in read_faces(&path) {
			// 以 `.` 开头的家族是系统的私有字体（`.SF NS Mono`、`.Apple Color Emoji UI`、
			// 各种 `.ADT *` / `.Al * PUA`）：界面上不该让用户选，选了也没有预期效果
			if face.family.starts_with('.') {
				continue;
			}
			// 图标/符号字体：名字正常，但没有 Unicode cmap，选它整屏是方块
			if !face.unicode_map {
				if !skipped.contains(&face.family) {
					skipped.push(face.family.clone());
				}
				continue;
			}
			// 同一家族常有多个字重（Regular/Bold/Italic）分布在几个文件里，
			// 抢到名字就先登记者可能是个 Bold——**Regular 优先**
			let regular = is_regular(&face.subfamily);
			match out.get(&face.family) {
				Some(existing) if existing.regular || !regular => {},
				_ => {
					out.insert(
						face.family.clone(),
						SystemFont {
							family: face.family,
							path: path.clone(),
							index: face.index,
							monospaced: face.monospaced,
							regular,
						},
					);
				},
			}
		}
	}
}

/// 扩展名判断。`.otc` 也是字体集合，与 `.ttc` 同构。
fn is_font_file(path: &Path) -> bool {
	path.extension()
		.and_then(|ext| ext.to_str())
		.is_some_and(|ext| {
			matches!(
				ext.to_ascii_lowercase().as_str(),
				"ttf" | "ttc" | "otf" | "otc"
			)
		})
}

/// 各平台的字体目录。平台差异只集中在这里。
fn font_dirs() -> Vec<PathBuf> {
	let mut dirs = Vec::new();

	if cfg!(target_os = "windows") {
		dirs.extend(windows_font_dirs());
	} else if cfg!(target_os = "macos") {
		dirs.push(PathBuf::from("/System/Library/Fonts"));
		dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
		dirs.push(PathBuf::from("/Library/Fonts"));
		if let Some(home) = std::env::var_os("HOME") {
			dirs.push(PathBuf::from(home).join("Library/Fonts"));
		}
		// 苹方这类系统字体不在上面几个目录里，而在资产包里（见
		// [`macos_asset_font_dirs`]）。不加这一条，用户在终端里根本选不到苹方。
		dirs.extend(macos_asset_font_dirs());
	} else {
		dirs.push(PathBuf::from("/usr/share/fonts"));
		dirs.push(PathBuf::from("/usr/local/share/fonts"));
		if let Some(home) = std::env::var_os("HOME") {
			let home = PathBuf::from(home);
			dirs.push(home.join(".local/share/fonts"));
			dirs.push(home.join(".fonts"));
		}
	}

	dirs
}

/// Windows 的字体目录。
///
/// 只有两处：系统字体目录，和「当前用户」的字体目录（Windows 10 1809 起允许
/// 免管理员安装字体，落在 `%LOCALAPPDATA%\Microsoft\Windows\Fonts`）。
///
/// **不扫别处**，两个理由都是实测出来的：
/// - `C:\Windows\WinSxS` 里有大量字体文件的组件存储副本，扫它只会拿到成百上千
///   个重复项（同一家族一堆文件），启动还要多花几秒；
/// - 注册表 `HKLM\...\CurrentVersion\Fonts` 里存的是**裸文件名**（无一条带完整
///   路径），也就是说系统里的字体确实都在 `C:\Windows\Fonts`，读注册表一无所获。
///   `C:\ProgramData\Microsoft\Windows\Fonts` 与 Adobe 的共享字体目录在干净的
///   Windows 上并不存在，不猜路径。
fn windows_font_dirs() -> Vec<PathBuf> {
	let windir =
		std::env::var_os("WINDIR").map_or_else(|| PathBuf::from("C:/Windows"), PathBuf::from);
	let mut dirs = vec![windir.join("Fonts")];
	if let Some(appdata) = std::env::var_os("LOCALAPPDATA") {
		dirs.push(PathBuf::from(appdata).join("Microsoft/Windows/Fonts"));
	}
	dirs
}

/// macOS 资产包里的字体目录。
///
/// macOS 把一部分系统字体（苹方、不少语言包）塞进 `/System/Library/AssetsV2`
/// 的资产包里，路径形如
/// `com_apple_MobileAsset_Font8/<hash>.asset/AssetData/PingFang.ttc`——它们
/// 不在 `/System/Library/Fonts` 下，所以只扫那几个目录时**根本列不出苹方**。
///
/// **只认名字以 `com_apple_MobileAsset_Font` 开头的目录**：AssetsV2 下还有
/// 几十个非字体资产（图标、证书吊销列表、语音包……），整个递归会把启动拖慢
/// 且一无所获。单是 `Font8` 就 1.1GB，但里面只有几十个字体文件，
/// 而 [`read_faces`] 只 seek 读表目录，不整读文件。
fn macos_asset_font_dirs() -> Vec<PathBuf> {
	const ROOT: &str = "/System/Library/AssetsV2";
	let Ok(entries) = std::fs::read_dir(ROOT) else {
		return Vec::new();
	};

	entries
		.flatten()
		.map(|entry| entry.path())
		.filter(|path| {
			path.is_dir()
				&& path
					.file_name()
					.and_then(|name| name.to_str())
					.is_some_and(|name| name.starts_with("com_apple_MobileAsset_Font"))
		})
		.collect()
}

/// 一个 face 的解析结果（还没决定要不要收进字体表）。
struct Face {
	/// 家族名。
	family: String,
	/// 子家族名（Regular / Bold…）。
	subfamily: String,
	/// 作者声明的等宽（或实测）。
	monospaced: bool,
	/// 文件内的序号。
	index: u32,
	/// 有没有能渲染 Unicode 文本的 `cmap`（见 [`has_unicode_cmap`]）。
	unicode_map: bool,
}

/// 读一个字体文件里的所有 face。
fn read_faces(path: &Path) -> Vec<Face> {
	let Ok(mut file) = File::open(path) else {
		return Vec::new();
	};
	let Some(offsets) = face_offsets(&mut file) else {
		return Vec::new();
	};

	let mut out = Vec::new();
	for (index, offset) in offsets {
		if let Some(face) = read_face(&mut file, offset, index) {
			out.push(face);
		}
	}
	out
}

/// `name` 表里的子家族名（Regular / Bold / Italic…）判断正体。
///
/// 少数老字体写 `Book` / `Normal` / `Roman`，一并认。
fn is_regular(subfamily: &str) -> bool {
	let name = subfamily.trim().to_lowercase();
	if name.is_empty() {
		return false;
	}
	// "Bold Italic" 这类组合里含 bold/italic 就不是正体
	if name.contains("bold") || name.contains("italic") || name.contains("oblique") {
		return false;
	}
	matches!(name.as_str(), "regular" | "book" | "normal" | "roman")
}

/// 文件里每个 face 的表目录起点。
///
/// `ttcf` 是字体集合（一个文件多个字体），其余按单字体处理。
fn face_offsets(file: &mut File) -> Option<Vec<(u32, u64)>> {
	let mut header = [0u8; 12];
	file.seek(SeekFrom::Start(0)).ok()?;
	file.read_exact(&mut header).ok()?;

	if &header[0..4] != b"ttcf" {
		return Some(vec![(0, 0)]);
	}

	let count = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
	// 字体集合的 face 数不可能很多；给个上限防止坏文件让我们分配一大块
	if count == 0 || count > 512 {
		return None;
	}

	let mut raw = vec![0u8; count * 4];
	file.read_exact(&mut raw).ok()?;

	let offsets = raw
		.as_chunks::<4>()
		.0
		.iter()
		.enumerate()
		.map(|(index, chunk)| {
			(
				index as u32,
				u64::from(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
			)
		})
		.collect();

	Some(offsets)
}

/// 从一个 face 的表目录里取家族名、子家族名、等宽标记与「有无文字字形」。
fn read_face(file: &mut File, offset: u64, index: u32) -> Option<Face> {
	file.seek(SeekFrom::Start(offset)).ok()?;

	let mut header = [0u8; 12];
	file.read_exact(&mut header).ok()?;
	let num_tables = u16::from_be_bytes([header[4], header[5]]) as usize;
	if num_tables == 0 || num_tables > 512 {
		return None;
	}

	let mut dir = vec![0u8; num_tables * 16];
	file.read_exact(&mut dir).ok()?;

	let mut tables = TableDir::default();
	for chunk in dir.as_chunks::<16>().0 {
		let tag = &chunk[0..4];
		let table_offset = u32::from_be_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
		let length = u32::from_be_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);
		match tag {
			b"name" => tables.name = Some((table_offset, length)),
			b"post" => tables.post = Some((table_offset, length)),
			b"cmap" => tables.cmap = Some((table_offset, length)),
			b"hhea" => tables.hhea = Some((table_offset, length)),
			b"hmtx" => tables.hmtx = Some((table_offset, length)),
			_ => {},
		}
	}

	let (name_offset, name_length) = tables.name?;
	let name_data = read_table(file, name_offset, name_length, 1_048_576)?;
	// 家族名优先取 Typographic Family(16)：老式命名会把字重塞进 Family，
	// 出现 "Arial Bold" 这种「家族」，同一字体就被拆成好几项
	let family = name_string(&name_data, &[16, 1])?;
	let subfamily = name_string(&name_data, &[17, 2]).unwrap_or_default();

	// 没有 cmap 的字体渲染不出任何字符，留着只会让用户白选一次
	let (cmap_offset, cmap_length) = tables.cmap?;
	let cmap = read_table(file, cmap_offset, cmap_length, 2_000_000)?;
	let unicode_map = has_unicode_cmap(&cmap);

	// 先看 `post` 表声明的 `isFixedPitch`（表头偏移 12..16，Fixed 16.16）：
	// 命中就不用再看前进宽度了
	let monospaced = tables.fixed_pitch(file) || tables.metrics_agree(file, &cmap);

	Some(Face {
		family,
		subfamily,
		monospaced,
		index,
		unicode_map,
	})
}

/// 这个 face 有没有能渲染 Unicode 文本的 `cmap`。
///
/// `C:\Windows\Fonts` 里混着一批**图标/符号字体**：Marlett（窗口按钮）、
/// Wingdings（1/2/3）、Webdings、Symbol。它们的 `name` 表里有正常家族名、也有
/// 完整字形，但 `cmap` 只声明了 Windows *符号* 编码 `(3,0)`（或 Mac `(1,0)`），
/// 一个 Unicode 码位都没有——选它们当终端字体，整屏都是 `.notdef` 方块。
///
/// 判据就用这一条：**至少有一张能用的 Unicode 子表**。比按名字列黑名单可靠
/// （新系统装了什么图标字体，名单是跟不上的），也**不会误伤只覆盖单一文种的
/// 字体**——藏文、卡纳达文、缅甸文这些都有正常的 `(3,1)` 子表，本机实测
/// 按「有没有拉丁字母」判会误杀 160 多个。
fn has_unicode_cmap(cmap: &[u8]) -> bool {
	if cmap.len() < 4 {
		return false;
	}
	let count = u16::from_be_bytes([cmap[2], cmap[3]]) as usize;

	for index in 0..count {
		let record = 4 + index * 8;
		let Some(head) = cmap.get(record..record + 8) else {
			return false;
		};
		let platform = u16::from_be_bytes([head[0], head[1]]);
		let encoding = u16::from_be_bytes([head[2], head[3]]);
		// 与 [`cmap_glyph`] 认的编码保持一致；(3,0) 是符号编码，映射的是私用区
		// 或 0xF0xx，与 Unicode 文本无关
		if !matches!((platform, encoding), (3, 10) | (3, 1) | (0, _)) {
			continue;
		}
		let offset = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
		let Some(sub) = cmap.get(offset..) else {
			continue;
		};
		let Some(format) = sub
			.first()
			.zip(sub.get(1))
			.map(|(a, b)| u16::from_be_bytes([*a, *b]))
		else {
			continue;
		};
		if matches!(format, 4 | 12) {
			return true;
		}
	}

	false
}

/// 一个 face 里我们关心的几张表的位置。
#[derive(Debug, Default)]
struct TableDir {
	name: Option<(u32, u32)>,
	post: Option<(u32, u32)>,
	cmap: Option<(u32, u32)>,
	hhea: Option<(u32, u32)>,
	hmtx: Option<(u32, u32)>,
}

impl TableDir {
	/// `post.isFixedPitch`。缺表或读不出来按「不是」处理。
	fn fixed_pitch(&self, file: &mut File) -> bool {
		let Some((offset, length)) = self.post else {
			return false;
		};
		if length < 16 {
			return false;
		}
		let mut post = [0u8; 16];
		if file.seek(SeekFrom::Start(u64::from(offset))).is_err()
			|| file.read_exact(&mut post).is_err()
		{
			return false;
		}
		u32::from_be_bytes([post[12], post[13], post[14], post[15]]) != 0
	}

	/// 实测：`M` / `i` / `W` / `.` 的前进宽度是否全相同。
	///
	/// `cmap` 由调用方传入（判断「有没有文字字形」时已经读过一次），不重复读盘。
	fn metrics_agree(&self, file: &mut File, cmap: &[u8]) -> bool {
		let (Some((hhea_at, hhea_len)), Some((hmtx_at, hmtx_len))) = (self.hhea, self.hmtx) else {
			return false;
		};

		let Some(hhea) = read_table(file, hhea_at, hhea_len, 64) else {
			return false;
		};
		if hhea.len() < 36 {
			return false;
		}
		let metrics_count = u16::from_be_bytes([hhea[34], hhea[35]]) as usize;
		if metrics_count == 0 {
			return false;
		}
		let Some(hmtx) = read_table(file, hmtx_at, hmtx_len, 8_000_000) else {
			return false;
		};

		let advance = |glyph: u16| -> Option<u16> {
			// 超过 numberOfHMetrics 的字形沿用最后一条记录
			let index = (glyph as usize).min(metrics_count - 1);
			let at = index * 4;
			let pair = hmtx.get(at..at + 2)?;
			Some(u16::from_be_bytes([pair[0], pair[1]]))
		};

		let mut widths = [0u16; 4];
		for (slot, ch) in widths.iter_mut().zip(['M', 'i', 'W', '.']) {
			let Some(glyph) = cmap_glyph(cmap, ch) else {
				return false;
			};
			let Some(width) = advance(glyph) else {
				return false;
			};
			*slot = width;
		}
		widths.iter().all(|width| *width == widths[0])
	}
}

/// 读一张表。长度超上限当作坏文件，不读。
fn read_table(file: &mut File, offset: u32, length: u32, max: u32) -> Option<Vec<u8>> {
	if length == 0 || length > max {
		return None;
	}
	let mut data = vec![0u8; length as usize];
	file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
	file.read_exact(&mut data).ok()?;
	Some(data)
}

/// 在 `cmap` 表里查一个字符的字形编号。
///
/// 只认 `format 4`（BMP）与 `format 12`（含增补平面）——覆盖了所有常见字体。
/// 子表优先选 Windows Unicode（3/10、3/1），其次 Unicode 平台（0/x）。
fn cmap_glyph(cmap: &[u8], ch: char) -> Option<u16> {
	if cmap.len() < 4 {
		return None;
	}
	let count = u16::from_be_bytes([cmap[2], cmap[3]]) as usize;

	let mut best: Option<(u8, usize)> = None;
	for index in 0..count {
		let record = 4 + index * 8;
		let head = cmap.get(record..record + 8)?;
		let platform = u16::from_be_bytes([head[0], head[1]]);
		let encoding = u16::from_be_bytes([head[2], head[3]]);
		let offset = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;

		let rank = match (platform, encoding) {
			(3, 10) => 0,
			(3, 1) => 1,
			(0, _) => 2,
			_ => continue,
		};
		if best.is_none_or(|(best_rank, _)| rank < best_rank) {
			best = Some((rank, offset));
		}
	}

	let (_, offset) = best?;
	let sub = cmap.get(offset..)?;
	let format = u16::from_be_bytes([*sub.first()?, *sub.get(1)?]);
	let code = u32::from(ch);

	match format {
		4 => glyph_from_format4(sub, code),
		12 => glyph_from_format12(sub, code),
		_ => None,
	}
}

fn glyph_from_format4(sub: &[u8], code: u32) -> Option<u16> {
	if code > 0xFFFF {
		return None;
	}
	let code = code as u16;
	let seg_count = u16::from_be_bytes([*sub.get(6)?, *sub.get(7)?]) as usize / 2;
	if seg_count == 0 {
		return None;
	}

	let end_at = 14;
	let start_at = end_at + seg_count * 2 + 2;
	let delta_at = start_at + seg_count * 2;
	let range_at = delta_at + seg_count * 2;

	for index in 0..seg_count {
		let end = u16::from_be_bytes([
			*sub.get(end_at + index * 2)?,
			*sub.get(end_at + index * 2 + 1)?,
		]);
		if code > end {
			continue;
		}
		let start = u16::from_be_bytes([
			*sub.get(start_at + index * 2)?,
			*sub.get(start_at + index * 2 + 1)?,
		]);
		if code < start {
			return None;
		}
		let delta = i16::from_be_bytes([
			*sub.get(delta_at + index * 2)?,
			*sub.get(delta_at + index * 2 + 1)?,
		]);
		let range_offset = u16::from_be_bytes([
			*sub.get(range_at + index * 2)?,
			*sub.get(range_at + index * 2 + 1)?,
		]);

		if range_offset == 0 {
			return Some((i32::from(code) + i32::from(delta)) as u16);
		}

		let at = range_at + index * 2 + range_offset as usize + (code - start) as usize * 2;
		let glyph = u16::from_be_bytes([*sub.get(at)?, *sub.get(at + 1)?]);
		if glyph == 0 {
			return None;
		}
		return Some((i32::from(glyph) + i32::from(delta)) as u16);
	}

	None
}

fn glyph_from_format12(sub: &[u8], code: u32) -> Option<u16> {
	let groups =
		u32::from_be_bytes([*sub.get(12)?, *sub.get(13)?, *sub.get(14)?, *sub.get(15)?]) as usize;

	for index in 0..groups {
		let at = 16 + index * 12;
		let start = u32::from_be_bytes([
			*sub.get(at)?,
			*sub.get(at + 1)?,
			*sub.get(at + 2)?,
			*sub.get(at + 3)?,
		]);
		let end = u32::from_be_bytes([
			*sub.get(at + 4)?,
			*sub.get(at + 5)?,
			*sub.get(at + 6)?,
			*sub.get(at + 7)?,
		]);
		let glyph = u32::from_be_bytes([
			*sub.get(at + 8)?,
			*sub.get(at + 9)?,
			*sub.get(at + 10)?,
			*sub.get(at + 11)?,
		]);
		if (start..=end).contains(&code) {
			return u16::try_from(glyph + (code - start)).ok();
		}
	}

	None
}

/// 从 `name` 表里取一条字符串。
///
/// `ids` 是要的名字编号，按优先级排列：`[1, 16]` 取家族名（Family / Typographic
/// Family），`[2, 17]` 取子家族名（Regular / Bold…）。同一编号有多条语言版本时，
/// 优先 Windows 平台英文——各平台字体里它最稳定。
fn name_string(data: &[u8], ids: &[u16]) -> Option<String> {
	if data.len() < 6 {
		return None;
	}
	let count = u16::from_be_bytes([data[2], data[3]]) as usize;
	let string_offset = u16::from_be_bytes([data[4], data[5]]) as usize;

	let mut best: Option<(u8, String)> = None;
	for index in 0..count {
		let record = 6 + index * 12;
		if record + 12 > data.len() {
			break;
		}
		let chunk = &data[record..record + 12];
		let platform = u16::from_be_bytes([chunk[0], chunk[1]]);
		let encoding = u16::from_be_bytes([chunk[2], chunk[3]]);
		let language = u16::from_be_bytes([chunk[4], chunk[5]]);
		let name_id = u16::from_be_bytes([chunk[6], chunk[7]]);
		let length = u16::from_be_bytes([chunk[8], chunk[9]]) as usize;
		let offset = u16::from_be_bytes([chunk[10], chunk[11]]) as usize;

		let Some(id_rank) = ids.iter().position(|id| *id == name_id) else {
			continue;
		};
		let start = string_offset + offset;
		let Some(raw) = data.get(start..start + length) else {
			continue;
		};

		let text = match (platform, encoding) {
			// Windows 平台：UTF-16BE
			(3, _) => utf16be(raw),
			// Macintosh 平台：单字节，名字基本是 ASCII
			(1, _) => raw.iter().map(|byte| *byte as char).collect::<String>(),
			_ => continue,
		};
		let text = text.trim().to_string();
		if text.is_empty() {
			continue;
		}

		let locale_rank = if platform == 3 && language == 0x0409 {
			0
		} else if platform == 3 {
			1
		} else {
			2
		};
		let score = (id_rank as u8) * 4 + locale_rank;

		if best
			.as_ref()
			.is_none_or(|(best_score, _)| score < *best_score)
		{
			best = Some((score, text));
		}
	}

	best.map(|(_, text)| text)
}

fn utf16be(bytes: &[u8]) -> String {
	let units: Vec<u16> = bytes
		.as_chunks::<2>()
		.0
		.iter()
		.map(|pair| u16::from_be_bytes(*pair))
		.collect();
	String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn face(family: &str, monospaced: bool) -> SystemFont {
		SystemFont {
			family: family.to_string(),
			path: PathBuf::new(),
			index: 0,
			monospaced,
			regular: true,
		}
	}

	#[test]
	fn displayable_filter_drops_names_the_ui_cannot_render() {
		// macOS 上真实存在的三个例子：两个阿拉伯文、一个天城文，都只有本地化名
		let fonts = [
			face("Menlo", true),
			face("البيان", false),
			face("गुजराती एचटी", false),
		];

		// 模拟「界面字体只有拉丁字形」
		let kept = retain_displayable(&fonts, |name| name.is_ascii());
		assert_eq!(
			kept.iter().map(|f| f.family.as_str()).collect::<Vec<_>>(),
			vec!["Menlo"]
		);
	}

	#[test]
	fn displayable_filter_keeps_cjk_when_the_ui_has_cjk_glyphs() {
		// 界面挂了中文字体时，纯中文家族名是能显示的——不能图省事按 ASCII 一刀切
		let fonts = [face("冬青黑体", true), face("البيان", false)];
		let kept = retain_displayable(&fonts, |name| {
			!name.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c))
		});
		assert_eq!(
			kept.iter().map(|f| f.family.as_str()).collect::<Vec<_>>(),
			vec!["冬青黑体"]
		);
	}

	#[test]
	fn egui_cannot_render_the_localized_names() {
		// 判据本身要能用：默认界面字体（Hack + Ubuntu）没有阿拉伯与天城文字形，
		// 所以 `has_glyphs` 对这些名字必须是 false，拉丁名必须是 true。
		//
		// 若哪天 epaint 的默认字体补上了阿拉伯字形，这条会失败——那时的正确
		// 反应是把过滤放开，而不是改断言。
		let ctx = egui::Context::default();
		// 0.36 没有 `Context::run`，手动走一遍 pass，字形表才会建起来
		ctx.begin_pass(egui::RawInput::default());
		let body = egui::TextStyle::Body.resolve(&ctx.style_of(egui::Theme::Dark));

		assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&body, "Menlo")));
		assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&body, "Courier New")));
		assert!(!ctx.fonts_mut(|fonts| fonts.has_glyphs(&body, "البيان")));
		assert!(!ctx.fonts_mut(|fonts| fonts.has_glyphs(&body, "गुजराती एचटी")));
		// `FullOutput` 里的纹理增量必须在 Drop 前处理掉（epaint 有 debug_assert）
		let mut output = ctx.end_pass();
		output.textures_delta.clear();
	}

	#[test]
	fn real_catalog_hides_only_unrenderable_names() {
		// 拿真实系统字体表 + 真实 egui 字体跑一遍完整过滤，确认：
		// 被隐藏的都是「名字里没有拉丁字母」的本地化名，常见等宽字体一个不少。
		let ctx = egui::Context::default();
		ctx.begin_pass(egui::RawInput::default());
		let body = egui::TextStyle::Body.resolve(&ctx.style_of(egui::Theme::Dark));

		let all = all();
		let kept = retain_displayable(all, |name| {
			ctx.fonts_mut(|fonts| fonts.has_glyphs(&body, name))
		});
		let mut output = ctx.end_pass();
		output.textures_delta.clear();

		let hidden: Vec<&str> = all
			.iter()
			.filter(|font| !kept.iter().any(|k| k.family == font.family))
			.map(|font| font.family.as_str())
			.collect();

		for name in &hidden {
			assert!(
				!name.chars().any(|c| c.is_ascii_alphabetic()),
				"误隐藏了拉丁名字的字体：{name}"
			);
		}
		for want in ["Menlo", "Monaco", "Courier New"] {
			if all.iter().any(|font| font.family == want) {
				assert!(
					kept.iter().any(|font| font.family == want),
					"{want} 被误过滤了"
				);
			}
		}

		// 本机（以及 CI 的 macOS runner）都带 Geeza Pro，用它确认这批确实被隐藏
		if all.iter().any(|font| font.family == "Geeza Pro") {
			assert!(
				hidden.len() >= 10,
				"应当隐藏十来个阿拉伯/天城文名字，实际 {}：{hidden:?}",
				hidden.len()
			);
		}
	}

	#[test]
	fn font_dirs_are_absolute() {
		for dir in font_dirs() {
			assert!(
				dir.is_absolute(),
				"字体目录应当是绝对路径：{}",
				dir.display()
			);
		}
	}

	/// 数一个目录里有多少字体文件（按 [`collect`] 的深度规则走）。
	///
	/// 用来判断「资产目录里到底有没有东西」——只看目录在不在是不够的。
	///
	/// 跟着调用方一起只在 macOS 编译：交叉 check 到 Windows 目标时那条测试被
	/// `cfg` 掉，这个函数就没人用了，而交叉 clippy 带 `-D warnings`。
	#[cfg(target_os = "macos")]
	fn font_files_under(dir: &Path, depth: usize) -> usize {
		let Ok(entries) = std::fs::read_dir(dir) else {
			return 0;
		};
		let mut count = 0;
		for entry in entries.flatten() {
			let path = entry.path();
			if path.is_dir() {
				if depth > 0 {
					count += font_files_under(&path, depth - 1);
				}
			} else if is_font_file(&path) {
				count += 1;
			}
		}
		count
	}

	/// 资产包里的字体必须被扫进来。
	///
	/// 苹方只存在于 `/System/Library/AssetsV2/com_apple_MobileAsset_Font*/`，
	/// 只扫 `/System/Library/Fonts` 是列不出它的——用户在设置里根本选不到。
	#[cfg(target_os = "macos")]
	#[test]
	fn asset_bundle_fonts_are_collected_on_macos() {
		let dirs = macos_asset_font_dirs();
		for dir in &dirs {
			assert!(
				dir.starts_with("/System/Library/AssetsV2"),
				"资产字体目录应当在 AssetsV2 下：{}",
				dir.display()
			);
		}

		// **目录存在不等于字体在里面**：macOS 的资产字体按需下载，CI
		// （macos-15-intel）上 `com_apple_MobileAsset_Font*` 常常是个空壳，
		// 要等真正用到某语言才装。只按「目录在不在」就断言，等于把「我这台
		// 装了苹方」当成所有 mac 的共性，CI 会一直红（就是这么红的）。
		let files: usize = dirs.iter().map(|dir| font_files_under(dir, 2)).sum();
		if files == 0 {
			return;
		}

		let from_assets = all()
			.iter()
			.filter(|font| font.path.starts_with("/System/Library/AssetsV2"))
			.count();
		assert!(
			from_assets > 0,
			"资产目录里有 {files} 个字体文件，却没有一个被扫描进字体表"
		);
	}

	#[test]
	fn font_extensions_are_recognised() {
		assert!(is_font_file(Path::new("a.ttf")));
		assert!(is_font_file(Path::new("a.TTC")));
		assert!(is_font_file(Path::new("a.otf")));
		assert!(!is_font_file(Path::new("a.txt")));
		assert!(!is_font_file(Path::new("a")));
	}

	/// 造一张 `cmap`（format 4，一个码位一段），指定平台/编码。
	///
	/// 用来喂 [`has_unicode_cmap`]，不依赖本机装了什么字体。`codes` 要升序。
	fn cmap_with(platform: u16, encoding: u16, codes: &[u16]) -> Vec<u8> {
		let seg_count = codes.len() + 1; // 末尾补一段 0xFFFF
		let mut data = Vec::new();
		// 表头 + 一条编码记录
		data.extend_from_slice(&0u16.to_be_bytes()); // version
		data.extend_from_slice(&1u16.to_be_bytes()); // numTables
		data.extend_from_slice(&platform.to_be_bytes());
		data.extend_from_slice(&encoding.to_be_bytes());
		data.extend_from_slice(&12u32.to_be_bytes()); // 子表偏移

		// format 4 子表：14 字节头 + endCode/startCode/idDelta/idRangeOffset 各 2*seg
		data.extend_from_slice(&4u16.to_be_bytes());
		data.extend_from_slice(&((16 + seg_count * 8) as u16).to_be_bytes()); // length
		data.extend_from_slice(&0u16.to_be_bytes()); // language
		data.extend_from_slice(&((seg_count * 2) as u16).to_be_bytes()); // segCountX2
		data.extend_from_slice(&[0u8; 6]); // searchRange / entrySelector / rangeShift

		let mut ends: Vec<u16> = codes.to_vec();
		ends.push(0xFFFF);
		for end in &ends {
			data.extend_from_slice(&end.to_be_bytes());
		}
		data.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
		for start in &ends {
			data.extend_from_slice(&start.to_be_bytes());
		}
		for (index, code) in codes.iter().enumerate() {
			// idDelta = 字形编号 - 码位；字形编号取 1..=n，绕开 .notdef
			let delta = index as i32 + 1 - i32::from(*code);
			data.extend_from_slice(&(delta as i16).to_be_bytes());
		}
		data.extend_from_slice(&1i16.to_be_bytes()); // 0xFFFF 段的 idDelta
		data.extend_from_slice(&vec![0u8; seg_count * 2]); // idRangeOffset 全 0
		data
	}

	/// 图标字体不能混进字体表：选了整屏方块，比没有这个选项更糟。
	#[test]
	fn icon_fonts_without_unicode_cmap_are_rejected() {
		// Windows 的 Marlett / Wingdings / Webdings / Symbol 只有符号编码
		let symbol = cmap_with(3, 0, &[0xF020, 0xF021, 0xF022]);
		assert!(!has_unicode_cmap(&symbol));
		// 老式 Mac 编码同理
		let mac = cmap_with(1, 0, &[0x41, 0x42]);
		assert!(!has_unicode_cmap(&mac));
		assert!(!has_unicode_cmap(&[]));

		// 正常 Unicode 子表：(3,1) 与 (0,x) 都认
		assert!(has_unicode_cmap(&cmap_with(
			3,
			1,
			&[0x2E, 0x30, 0x4D, 0x69]
		)));
		assert!(has_unicode_cmap(&cmap_with(0, 4, &[0x4E00, 0x6C49])));
		// 只覆盖单一文种的字体（藏文、卡纳达文…）是正经文字字体，不能丢
		assert!(has_unicode_cmap(&cmap_with(3, 1, &[0xF40, 0xC95])));
	}

	/// 真字体表里不该再出现图标字体，常用字体也不能被误伤。
	#[cfg(target_os = "windows")]
	#[test]
	fn windows_icon_fonts_stay_out_of_the_list() {
		let names: Vec<&str> = all().iter().map(|font| font.family.as_str()).collect();
		for junk in ["Marlett", "Wingdings", "Webdings", "Symbol"] {
			assert!(!names.contains(&junk), "图标字体不该出现在字体表里：{junk}");
		}
		for want in ["Consolas", "Courier New", "SimSun"] {
			assert!(names.contains(&want), "常用字体被误过滤了：{want}");
		}
	}

	/// Windows 的扫描范围要收敛：组件存储里全是副本，进去就是成百上千个重复项。
	#[cfg(target_os = "windows")]
	#[test]
	fn windows_dirs_stay_out_of_the_component_store() {
		let dirs = windows_font_dirs();
		assert_eq!(dirs.len(), 2, "只该扫系统目录与用户目录：{dirs:?}");
		for dir in dirs {
			let text = dir.to_string_lossy().to_lowercase();
			assert!(
				!text.contains("winsxs") && !text.contains("installer"),
				"不该扫组件存储/安装缓存：{}",
				dir.display()
			);
		}
	}

	/// 造一张最小的 `name` 表来验解析，不依赖本机字体。
	#[test]
	fn family_name_prefers_windows_english() {
		let mut data = Vec::new();
		let records = 2u16;
		let string_offset = 6 + records * 12;
		data.extend_from_slice(&0u16.to_be_bytes()); // format
		data.extend_from_slice(&records.to_be_bytes());
		data.extend_from_slice(&string_offset.to_be_bytes());

		// 记录 1：Mac 平台，家族名 "MacFamily"（8 字节）
		let mac = b"MacFamily";
		push_record(&mut data, 1, 0, 0, 1, mac.len(), 0);
		// 记录 2：Windows 英文，家族名 "WinFamily"（UTF-16BE，18 字节）
		let win: String = "WinFamily".to_string();
		let win_bytes: Vec<u8> = win.encode_utf16().flat_map(u16::to_be_bytes).collect();
		push_record(&mut data, 3, 1, 0x0409, 1, win_bytes.len(), mac.len());
		data.extend_from_slice(mac);
		data.extend_from_slice(&win_bytes);

		assert_eq!(name_string(&data, &[1, 16]).as_deref(), Some("WinFamily"));
		assert_eq!(name_string(&data, &[2, 17]), None, "这条表里没有子家族名");
	}

	#[test]
	fn regular_subfamilies_are_recognised() {
		assert!(is_regular("Regular"));
		assert!(is_regular("Book"));
		assert!(is_regular("Normal"));
		assert!(is_regular("Roman"));
		assert!(!is_regular("Bold"));
		assert!(!is_regular("Bold Italic"));
		assert!(!is_regular("Italic"));
		assert!(!is_regular("Oblique"));
		assert!(!is_regular(""));
	}

	fn push_record(
		out: &mut Vec<u8>,
		platform: u16,
		encoding: u16,
		language: u16,
		name_id: u16,
		length: usize,
		offset: usize,
	) {
		out.extend_from_slice(&platform.to_be_bytes());
		out.extend_from_slice(&encoding.to_be_bytes());
		out.extend_from_slice(&language.to_be_bytes());
		out.extend_from_slice(&name_id.to_be_bytes());
		out.extend_from_slice(&(length as u16).to_be_bytes());
		out.extend_from_slice(&(offset as u16).to_be_bytes());
	}

	/// 本机至少能扫出一批字体，且里面有等宽的。
	///
	/// 这条只能在有字体目录的机器上跑；容器里没有字体就跳过。
	#[test]
	fn scan_finds_monospaced_fonts_on_this_host() {
		let fonts = all();
		if fonts.is_empty() {
			return;
		}
		// `--nocapture` 时用来核对实际扫到了什么
		eprintln!(
			"扫描到 {} 个字体，前 12 个等宽的：{:?}",
			fonts.len(),
			fonts
				.iter()
				.take(12)
				.map(|font| font.family.as_str())
				.collect::<Vec<_>>()
		);
		assert!(
			fonts.iter().any(|font| font.monospaced),
			"系统里应当至少有一个等宽字体"
		);
		// 排序规则：等宽的都在前面
		let first_not_mono = fonts.iter().position(|font| !font.monospaced);
		if let Some(index) = first_not_mono {
			assert!(
				fonts[index..].iter().all(|font| !font.monospaced),
				"等宽字体应当排在前面"
			);
		}
	}
}
