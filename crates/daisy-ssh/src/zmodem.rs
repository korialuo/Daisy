//! ZMODEM 传输：握手检测 + 基于 `zmodem2` 纯状态机的发送/接收封装。
//!
//! 兼容 Linux 上 lrzsz 的 `rz` / `sz`：
//! - 远端 `rz`（接收端）启动后发 `**\x18B01...`（ZRINIT 十六进制头），
//!   本地作为发送端把用户选中的文件发过去；
//! - 远端 `sz`（发送端）启动后发 `**\x18B00...`（ZRQINIT 十六进制头），
//!   本地作为接收端接收文件，收到 ZFILE 描述后弹保存路径框。
//!
//! 本模块只做协议与文件读写，不碰 SSH / UI；`channel.rs` 负责把动作翻译成
//! 通道读写与 `LinkControlEvent`。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use daisy_term::{LinkControlEvent, ZmodemDirection};
use zmodem2::{Action, Event, FileInfo, Position, Receiver, Sender};

/// 谁发起了传输（即远端角色）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeRole {
	/// 远端是接收端（`rz`）：本地要发文件。
	RemoteReceiver,
	/// 远端是发送端（`sz`）：本地要收文件。
	RemoteSender,
}

/// 握手检测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectorOutput {
	/// 可以照常交给终端显示的前缀字节。
	pub passthrough: Vec<u8>,
	/// 识别出的握手：角色 + 握手头之后紧跟的剩余字节（要喂给协议引擎）。
	pub handshake: Option<(HandshakeRole, Vec<u8>)>,
	/// 是否刚吃掉了握手前的一小段暂存（调用方无需显示）。
	pub swallowed_carry: usize,
}

/// 在普通终端输出流里检测 ZMODEM 启动头。
///
/// 未匹配完整握手前，最多暂存 6 字节的「可能是握手前缀」的后缀；调用方
/// 需要在流安静时调用 [`Self::flush`] 把暂存内容还给终端（避免行尾的 `*`
/// 被无限期吞掉）。
#[derive(Default)]
pub struct ZmodemDetector {
	carry: Vec<u8>,
}

const ZMODEM_PATTERNS: [(&[u8], HandshakeRole); 4] = [
	(b"**\x18B00", HandshakeRole::RemoteSender),
	(b"**\x18B01", HandshakeRole::RemoteReceiver),
	(b"*\x18A\x00", HandshakeRole::RemoteSender),
	(b"*\x18A\x01", HandshakeRole::RemoteReceiver),
];

impl ZmodemDetector {
	/// 新建一个检测器。
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// 是否还压着一小段可疑前缀没放行。
	#[must_use]
	pub fn has_pending(&self) -> bool {
		!self.carry.is_empty()
	}

	/// 冲刷暂存前缀（流安静一段时间后调用），内容应照常输出到终端。
	pub fn flush(&mut self) -> Vec<u8> {
		std::mem::take(&mut self.carry)
	}

	/// 喂入一块输出字节，返回需要转发给终端的内容以及可能的握手。
	pub fn feed(&mut self, data: &[u8]) -> DetectorOutput {
		let had_carry = self.carry.len();
		let mut buf = std::mem::take(&mut self.carry);
		buf.extend_from_slice(data);

		// 找最早出现的完整握手（同位置优先更长模式）
		let mut best: Option<(usize, &[u8], HandshakeRole)> = None;
		for (pattern, role) in ZMODEM_PATTERNS {
			if let Some(pos) = find_subslice(&buf, pattern)
				&& best.is_none_or(|(bp, bpat, _)| {
					pos < bp || (pos == bp && pattern.len() > bpat.len())
				}) {
				best = Some((pos, pattern, role));
			}
		}

		if let Some((pos, pattern, role)) = best {
			let passthrough = buf[..pos].to_vec();
			let leftover = buf[pos + pattern.len()..].to_vec();
			self.carry.clear();
			return DetectorOutput {
				passthrough,
				handshake: Some((role, leftover)),
				swallowed_carry: had_carry,
			};
		}

		// 没匹配上：保留「可能是某个模式前缀」的最长后缀
		let mut keep = 0usize;
		for (pattern, _) in ZMODEM_PATTERNS {
			let max = (pattern.len() - 1).min(buf.len());
			for len in (1..=max).rev() {
				if buf.ends_with(&pattern[..len]) {
					keep = keep.max(len);
					break;
				}
			}
		}
		let split = buf.len() - keep;
		let passthrough = buf[..split].to_vec();
		self.carry = buf[split..].to_vec();
		DetectorOutput {
			passthrough,
			handshake: None,
			swallowed_carry: had_carry,
		}
	}
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
	if needle.is_empty() || haystack.len() < needle.len() {
		return None;
	}
	haystack.windows(needle.len()).position(|w| w == needle)
}

/// 协议引擎产生的动作（全部为所有权数据，方便跨 await 使用）。
#[derive(Debug, PartialEq, Eq)]
pub enum ZAction {
	/// 把这串字节写到通道上；写完后调用 [`SendSession::wire_written`] /
	/// [`ReceiveSession::wire_written`]。
	WriteWire(Vec<u8>),
	/// 协议状态事件。
	Event(ZEvent),
	/// 暂时没有事可做，等更多输入或超时。
	Idle,
}

/// 协议状态事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZEvent {
	/// 接收端收到文件描述，需要界面选择保存路径。
	Offer {
		/// 清洗后的默认文件名。
		name: String,
		/// 文件大小（字节）。
		size: Option<u64>,
	},
	/// 单个文件完成。
	FileCompleted {
		/// 文件名。
		name: String,
		/// 文件大小（字节）。
		size: Option<u64>,
	},
	/// 会话正常完成。
	SessionCompleted,
	/// 会话被取消/中止。
	Aborted,
}

/// 进度快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
	/// 当前文件名。
	pub name: String,
	/// 已传输字节数（当前文件）。
	pub transferred: u64,
	/// 总字节数（当前文件）。
	pub total: Option<u64>,
}

/// 清理远端提供的文件名：只保留基名并去掉路径分隔符/非法字符。
///
/// 远端可以发任意名字（ZMODEM 原始文件名允许带目录），绝不能直接用它拼
/// 保存路径——否则一个名为 `../../.ssh/authorized_keys` 的文件就能写到
/// 目录外。
#[must_use]
pub fn sanitize_remote_name(raw: &[u8]) -> String {
	let lossy = String::from_utf8_lossy(raw);
	let base = lossy.rsplit(['/', '\\']).next().unwrap_or("");
	let cleaned: String = base
		.chars()
		.filter(|ch| !ch.is_control() && !matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
		.collect();
	let trimmed = cleaned.trim().trim_matches('.');
	if trimmed.is_empty() {
		"download.bin".to_string()
	} else {
		trimmed.to_string()
	}
}

/// 取消序列：10 个 CAN + 10 个退格（与 lrzsz / zmodem2 一致）。
#[must_use]
pub fn abort_sequence() -> Vec<u8> {
	const ABORT: [u8; 20] = [
		0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x08, 0x08, 0x08, 0x08, 0x08,
		0x08, 0x08, 0x08, 0x08, 0x08,
	];
	ABORT.to_vec()
}

// ==================== 发送端（对端 rz） ====================

struct SendFile {
	path: PathBuf,
	name: String,
	size: u32,
}

/// 本地发送文件给远端 `rz`。
pub struct SendSession {
	sender: Sender,
	files: Vec<SendFile>,
	index: usize,
	file: Option<File>,
	transferred: u64,
	skipped: Vec<String>,
	sent_files: usize,
	aborted: bool,
}

impl SendSession {
	/// 准备发送 `paths`。会先校验文件可读、大小不超过 ZMODEM 4GB 限制。
	pub fn new(paths: &[PathBuf]) -> Result<Self, String> {
		if paths.is_empty() {
			return Err("没有选择要发送的文件".to_string());
		}
		let mut files = Vec::with_capacity(paths.len());
		for path in paths {
			let meta = std::fs::metadata(path)
				.map_err(|error| format!("无法读取 {}：{error}", path.display()))?;
			if !meta.is_file() {
				return Err(format!("{} 不是普通文件", path.display()));
			}
			let size = u32::try_from(meta.len())
				.map_err(|_| format!("{} 超过 ZMODEM 的 4GB 限制", path.display()))?;
			let name = path
				.file_name()
				.and_then(|name| name.to_str())
				.unwrap_or("file.bin")
				.to_string();
			if name.is_empty() || name.len() > 256 {
				return Err(format!("文件名不可用：{name:?}"));
			}
			files.push(SendFile {
				path: path.clone(),
				name,
				size,
			});
		}
		let sender = Sender::new().map_err(|error| format!("ZMODEM 初始化失败：{error}"))?;
		let mut session = Self {
			sender,
			files,
			index: 0,
			file: None,
			transferred: 0,
			skipped: Vec::new(),
			sent_files: 0,
			aborted: false,
		};
		session.start_current()?;
		Ok(session)
	}

	fn start_current(&mut self) -> Result<(), String> {
		let file_meta = &self.files[self.index];
		let file = File::open(&file_meta.path)
			.map_err(|error| format!("无法打开 {}：{error}", file_meta.path.display()))?;
		self.sender
			.start_file(FileInfo::new(
				file_meta.name.as_bytes(),
				Some(Position::new(file_meta.size)),
			))
			.map_err(|error| format!("ZMODEM 开始发送失败：{error}"))?;
		self.file = Some(file);
		self.transferred = 0;
		Ok(())
	}

	/// 喂入来自通道的协议字节，返回消费了多少。
	pub fn feed_wire(&mut self, data: &[u8]) -> Result<usize, String> {
		self.sender
			.submit_wire(data)
			.map_err(|error| format!("ZMODEM 解析失败：{error}"))
	}

	/// 协议字节已写出 `n` 字节。
	pub fn wire_written(&mut self, n: usize) {
		self.sender.wire_written(n);
	}

	/// 对端长时间无数据时调用，驱动重传。
	pub fn timeout(&mut self) -> Result<(), String> {
		self.sender
			.timeout()
			.map_err(|error| format!("ZMODEM 超时处理失败：{error}"))
	}

	/// 请求中止（排队发送 CAN 序列）。
	pub fn abort(&mut self) {
		self.aborted = true;
		self.sender.abort();
	}

	/// 当前进度。
	#[must_use]
	pub fn progress(&self) -> Option<Progress> {
		let current = self.files.get(self.index)?;
		Some(Progress {
			name: current.name.clone(),
			transferred: self.transferred,
			total: Some(u64::from(current.size)),
		})
	}

	/// 结果摘要（会话结束后）。
	#[must_use]
	pub fn summary(&self) -> String {
		if self.aborted {
			return "ZMODEM 发送已取消".to_string();
		}
		if self.skipped.is_empty() {
			format!("ZMODEM 已发送 {} 个文件", self.sent_files)
		} else {
			format!(
				"ZMODEM 已发送 {} 个文件（对方跳过 {} 个：{}）",
				self.sent_files,
				self.skipped.len(),
				self.skipped.join("、")
			)
		}
	}

	/// 推进状态机一步。
	pub fn next_action(&mut self) -> Result<ZAction, String> {
		loop {
			match self.sender.poll() {
				Action::WriteWire(bytes) => return Ok(ZAction::WriteWire(bytes.to_vec())),
				Action::ReadFile { offset, max_len } => {
					let name = self.files[self.index].name.clone();
					let file = self
						.file
						.as_mut()
						.ok_or_else(|| format!("ZMODEM 内部错误：{name} 未打开"))?;
					file.seek(SeekFrom::Start(u64::from(offset.get())))
						.map_err(|error| format!("读取 {name} 失败：{error}"))?;
					let mut buffer = vec![0u8; max_len];
					let read = file
						.read(&mut buffer)
						.map_err(|error| format!("读取 {name} 失败：{error}"))?;
					if read == 0 && u64::from(offset.get()) < u64::from(self.files[self.index].size)
					{
						return Err(format!("{name} 在传输过程中变短了"));
					}
					self.sender
						.submit_file(&buffer[..read])
						.map_err(|error| format!("ZMODEM 发送数据失败：{error}"))?;
					self.transferred = u64::from(offset.get()) + read as u64;
				},
				Action::Event(Event::FileCompleted) => {
					let skipped = self.sender.last_file_skipped();
					let name = self.files[self.index].name.clone();
					self.file = None;
					if skipped {
						self.skipped.push(name);
					} else {
						self.sent_files += 1;
					}
					if self.index + 1 < self.files.len() {
						self.index += 1;
						self.start_current()?;
					} else {
						self.sender
							.finish()
							.map_err(|error| format!("ZMODEM 结束失败：{error}"))?;
					}
				},
				Action::Event(Event::SessionCompleted) => {
					return Ok(ZAction::Event(ZEvent::SessionCompleted));
				},
				Action::Event(Event::Aborted) => {
					self.aborted = true;
					return Ok(ZAction::Event(ZEvent::Aborted));
				},
				Action::Idle => return Ok(ZAction::Idle),
				Action::WriteFile(_) => {
					return Err("ZMODEM 内部错误：发送端收到写文件动作".to_string());
				},
				_ => {},
			}
		}
	}
}

// ==================== 接收端（对端 sz） ====================

/// 接收中的文件。数据先写到临时文件，等界面选好保存位置后再改名过去。
struct Delivery {
	name: String,
	temp_path: PathBuf,
	/// 界面选定的最终路径；`None` 表示用户还没确认。
	target: Option<PathBuf>,
	completed: bool,
	written: u64,
}

struct ReceiveFile {
	name: String,
	size: Option<u64>,
	delivery: usize,
	file: File,
	written: u64,
}

/// 对端回 ZFIN 后等 "OO" 的宽限时间。
///
/// lrzsz 0.12.21 在 PTY 上退出时会 `tcflush(TCIOFLUSH)`，末端的 "OO" 可能被
/// 直接冲掉；等不到 "OO" 时不能无限重发 ZFIN，稍微等一下就按完成收尾，
/// 并把后面紧跟的 shell 输出留给终端。
const FINISH_GRACE: Duration = Duration::from_millis(300);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_receive_path(name: &str) -> PathBuf {
	let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
	let prefix = format!("daisy-zmodem-{}-{}-", std::process::id(), seq);
	let short: String = name
		.chars()
		.take(200usize.saturating_sub(prefix.len()))
		.collect();
	std::env::temp_dir().join(format!("{prefix}{short}"))
}

/// 把临时文件移动到用户选定的位置；跨文件系统时退化为复制后删除。
fn move_temp_file(temp: &Path, target: &Path) -> Result<(), String> {
	match std::fs::rename(temp, target) {
		Ok(()) => Ok(()),
		Err(first_error) => {
			if std::fs::copy(temp, target).is_ok() {
				let _ = std::fs::remove_file(temp);
				return Ok(());
			}
			Err(format!("无法保存到 {}：{first_error}", target.display()))
		},
	}
}

/// 判断协议引擎写出的字节里是否包含 ZFIN 头。
fn wire_has_finish(bytes: &[u8]) -> bool {
	const PATTERNS: [&[u8]; 3] = [b"**\x18B08", b"*\x18A\x08", b"*\x18C\x08"];
	PATTERNS.iter().any(|pattern| {
		bytes
			.windows(pattern.len())
			.any(|window| window == *pattern)
	})
}

/// 本地接收远端 `sz` 发来的文件。
///
/// 收到文件描述后就立刻接受并写进临时文件，不阻塞协议等用户在保存框里操作；
/// 界面选好路径后再把临时文件移到目标位置。
pub struct ReceiveSession {
	receiver: Receiver,
	deliveries: Vec<Delivery>,
	current: Option<ReceiveFile>,
	aborted: bool,
	error: Option<String>,
	finish_sent: bool,
	finish_sent_at: Option<Instant>,
	finish_buf: Vec<u8>,
	protocol_done: bool,
	finished_emitted: bool,
	aborted_emitted: bool,
	leftover: Vec<u8>,
}

impl ReceiveSession {
	/// 新建接收端（手动确认文件，决定临时文件路径后再接受）。
	pub fn new() -> Result<Self, String> {
		let mut receiver =
			Receiver::new().map_err(|error| format!("ZMODEM 初始化失败：{error}"))?;
		receiver.set_manual_file_accept(true);
		Ok(Self {
			receiver,
			deliveries: Vec::new(),
			current: None,
			aborted: false,
			error: None,
			finish_sent: false,
			finish_sent_at: None,
			finish_buf: Vec::new(),
			protocol_done: false,
			finished_emitted: false,
			aborted_emitted: false,
			leftover: Vec::new(),
		})
	}

	/// 喂入来自通道的协议字节，返回消费了多少。
	pub fn feed_wire(&mut self, data: &[u8]) -> Result<usize, String> {
		if self.protocol_done {
			self.leftover.extend_from_slice(data);
			return Ok(data.len());
		}
		if self.finish_sent {
			self.push_finish_tail(data);
			return Ok(data.len());
		}
		self.receiver
			.submit_wire(data)
			.map_err(|error| format!("ZMODEM 解析失败：{error}"))
	}

	/// 处理回完 ZFIN 之后收到的字节：先剥掉十六进制头残留的行尾/流控字节，
	/// 再看是对端的 "OO" 还是已经回到 shell 的输出。
	fn push_finish_tail(&mut self, data: &[u8]) {
		self.finish_buf.extend_from_slice(data);
		// 只有孤零零一个 \r 时先等下一块，避免把后续 \n / 0x8a 当成普通输出
		if self.finish_buf == b"\r" {
			return;
		}
		let mut skip = 0;
		if self.finish_buf.first() == Some(&0x0d) {
			skip = 1;
			if matches!(self.finish_buf.get(skip), Some(0x0a | 0x8a)) {
				skip += 1;
			}
		} else if matches!(self.finish_buf.first(), Some(0x0a | 0x8a)) {
			skip = 1;
		}
		if self.finish_buf.get(skip) == Some(&0x11) {
			skip += 1;
		}
		if skip > 0 {
			self.finish_buf.drain(..skip);
		}
		if self.finish_buf.is_empty() {
			return;
		}
		if self.finish_buf.starts_with(b"OO") {
			self.finish_buf.drain(..2);
			self.leftover.append(&mut self.finish_buf);
			self.protocol_done = true;
		} else if self.finish_buf.len() >= 2 || self.finish_buf[0] != b'O' {
			self.leftover.append(&mut self.finish_buf);
			self.protocol_done = true;
		}
	}

	/// 协议字节已写出 `n` 字节。
	pub fn wire_written(&mut self, n: usize) {
		self.receiver.wire_written(n);
	}

	/// 对端长时间无数据时调用，驱动重传。
	pub fn timeout(&mut self) -> Result<(), String> {
		if self.protocol_done {
			return Ok(());
		}
		if self.finish_sent {
			if self
				.finish_sent_at
				.is_some_and(|at| at.elapsed() >= FINISH_GRACE)
			{
				if self.finish_buf != b"O"
					&& self.finish_buf != b"\r"
					&& !self.finish_buf.is_empty()
				{
					self.leftover.append(&mut self.finish_buf);
				} else {
					self.finish_buf.clear();
				}
				self.protocol_done = true;
			}
			// 等 OO 期间不再重发 ZFIN，免得把帧灌进已经回到 shell 的终端
			return Ok(());
		}
		self.receiver
			.timeout()
			.map_err(|error| format!("ZMODEM 超时处理失败：{error}"))
	}

	/// 请求中止（排队发送 CAN 序列）。
	pub fn abort(&mut self) {
		self.aborted = true;
		self.current = None;
		self.cleanup_temp_files();
		if !self.protocol_done {
			let _ = self.receiver.abort();
		}
	}

	fn cleanup_temp_files(&mut self) {
		for delivery in &self.deliveries {
			if delivery.temp_path.exists() {
				let _ = std::fs::remove_file(&delivery.temp_path);
			}
		}
		self.deliveries.clear();
	}

	/// 界面选好保存路径：登记目标路径；文件已收完就立刻移动过去。
	pub fn set_save_target(&mut self, path: &Path) -> Result<(), String> {
		let Some(index) = self
			.deliveries
			.iter()
			.position(|delivery| delivery.target.is_none())
		else {
			return Ok(());
		};
		self.deliveries[index].target = Some(path.to_path_buf());
		if self.deliveries[index].completed {
			let temp_path = self.deliveries[index].temp_path.clone();
			move_temp_file(&temp_path, path)?;
		}
		Ok(())
	}

	/// 还没拿到界面保存路径的文件数。
	#[must_use]
	pub fn pending_save_count(&self) -> usize {
		self.deliveries
			.iter()
			.filter(|delivery| delivery.target.is_none())
			.count()
	}

	/// 当前进度。
	#[must_use]
	pub fn progress(&self) -> Option<Progress> {
		self.current.as_ref().map(|current| Progress {
			name: current.name.clone(),
			transferred: current.written,
			total: current.size,
		})
	}

	/// 结果摘要（会话结束后）。
	#[must_use]
	pub fn summary(&self) -> String {
		if let Some(error) = &self.error {
			return format!("ZMODEM 接收失败：{error}");
		}
		if self.aborted {
			return "ZMODEM 接收已取消".to_string();
		}
		let completed: Vec<&Delivery> = self
			.deliveries
			.iter()
			.filter(|delivery| delivery.completed)
			.collect();
		let bytes: u64 = completed.iter().map(|delivery| delivery.written).sum();
		if completed.len() <= 1 {
			match completed.first() {
				Some(delivery) => format!(
					"ZMODEM 已接收 {}（{}）",
					delivery.name,
					format_size(delivery.written)
				),
				None => "ZMODEM 接收结束".to_string(),
			}
		} else {
			format!(
				"ZMODEM 已接收 {} 个文件（共 {}）",
				completed.len(),
				format_size(bytes)
			)
		}
	}

	/// 取走协议结束后夹带的普通字节（通常是远端 shell 提示符）。
	pub fn take_leftover(&mut self) -> Vec<u8> {
		std::mem::take(&mut self.leftover)
	}

	/// 推进状态机一步。
	pub fn next_action(&mut self) -> Result<ZAction, String> {
		loop {
			if self.protocol_done {
				if self.aborted {
					if !self.aborted_emitted {
						self.aborted_emitted = true;
						return Ok(ZAction::Event(ZEvent::Aborted));
					}
					return Ok(ZAction::Idle);
				}
				if self.pending_save_count() == 0 {
					if !self.finished_emitted {
						self.finished_emitted = true;
						return Ok(ZAction::Event(ZEvent::SessionCompleted));
					}
					return Ok(ZAction::Idle);
				}
				// 协议已结束但用户还没在保存框确认完：保持会话，等回复
				return Ok(ZAction::Idle);
			}
			match self.receiver.poll() {
				Action::WriteWire(bytes) => {
					let bytes = bytes.to_vec();
					if !self.finish_sent && wire_has_finish(&bytes) {
						self.finish_sent = true;
						self.finish_sent_at = Some(Instant::now());
					}
					return Ok(ZAction::WriteWire(bytes));
				},
				Action::WriteFile(bytes) => {
					// 先拷出来，结束对 self.receiver 的借用，后面还要写文件并确认
					let data = bytes.to_vec();
					let current = self
						.current
						.as_mut()
						.ok_or_else(|| "ZMODEM 内部错误：没有打开接收文件".to_string())?;
					let temp_path = &self.deliveries[current.delivery].temp_path;
					current
						.file
						.write_all(&data)
						.map_err(|error| format!("写入 {} 失败：{error}", temp_path.display()))?;
					self.receiver
						.file_written(data.len())
						.map_err(|error| format!("ZMODEM 确认写入失败：{error}"))?;
					current.written += data.len() as u64;
					let index = current.delivery;
					let written = current.written;
					self.deliveries[index].written = written;
				},
				Action::Event(Event::FileStarted(info)) => {
					let name = sanitize_remote_name(info.name);
					let size = info.size.map(|position| u64::from(position.get()));
					let temp_path = temp_receive_path(&name);
					let file = File::create(&temp_path).map_err(|error| {
						format!("无法创建临时文件 {}：{error}", temp_path.display())
					})?;
					if let Err(error) = self.receiver.accept_file_at(0) {
						drop(file);
						let _ = std::fs::remove_file(&temp_path);
						return Err(format!("ZMODEM 接受文件失败：{error}"));
					}
					let index = self.deliveries.len();
					self.deliveries.push(Delivery {
						name: name.clone(),
						temp_path,
						target: None,
						completed: false,
						written: 0,
					});
					self.current = Some(ReceiveFile {
						name: name.clone(),
						size,
						delivery: index,
						file,
						written: 0,
					});
					return Ok(ZAction::Event(ZEvent::Offer { name, size }));
				},
				Action::Event(Event::FileCompleted) => {
					let event = match self.current.take() {
						Some(current) => {
							let ReceiveFile {
								name,
								size,
								delivery: index,
								file,
								written,
							} = current;
							drop(file);
							let target = {
								let delivery = &mut self.deliveries[index];
								delivery.completed = true;
								delivery.written = written;
								delivery.target.clone()
							};
							if let Some(target) = target {
								let temp_path = self.deliveries[index].temp_path.clone();
								if let Err(error) = move_temp_file(&temp_path, &target) {
									self.error = Some(error);
									self.aborted = true;
									self.cleanup_temp_files();
									self.protocol_done = true;
									self.aborted_emitted = true;
									return Ok(ZAction::Event(ZEvent::Aborted));
								}
							}
							ZEvent::FileCompleted { name, size }
						},
						None => ZEvent::FileCompleted {
							name: String::new(),
							size: None,
						},
					};
					return Ok(ZAction::Event(event));
				},
				Action::Event(Event::SessionCompleted) => {
					self.protocol_done = true;
				},
				Action::Event(Event::Aborted) => {
					self.aborted = true;
					self.current = None;
					self.cleanup_temp_files();
					self.protocol_done = true;
					self.aborted_emitted = true;
					return Ok(ZAction::Event(ZEvent::Aborted));
				},
				Action::Idle => return Ok(ZAction::Idle),
				Action::ReadFile { .. } => {
					return Err("ZMODEM 内部错误：接收端收到读文件动作".to_string());
				},
				_ => {},
			}
		}
	}
}

fn format_size(bytes: u64) -> String {
	if bytes >= 1024 * 1024 {
		format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
	} else if bytes >= 1024 {
		format!("{:.1} KB", bytes as f64 / 1024.0)
	} else {
		format!("{bytes} B")
	}
}

/// 一次 ZMODEM 交互的完整上层上下文。
enum ZmodemStage {
	/// 远端 `rz` 已就绪，等界面选要发送的文件。
	AwaitingFiles,
	/// 本地发送文件。
	Sending(Box<SendSession>),
	/// 本地接收文件（数据先落临时文件，界面选完保存位置后再移动）。
	Receiving(Box<ReceiveSession>),
}

/// `channel.rs` 的异步泵操作的状态包装：把「弹窗等待 / 协议推进 / 取消」
/// 收在一起，避免在泵循环里散落一堆 match。
pub struct ZmodemCtx {
	stage: ZmodemStage,
	wire_in: Vec<u8>,
	/// AwaitingFiles 阶段取消时还没发过 CAN 序列。
	awaiting_abort_sent: bool,
	cancelled: bool,
}

impl ZmodemCtx {
	/// 远端 `rz` 就绪，等界面选文件。
	#[must_use]
	pub fn awaiting_files() -> Self {
		Self {
			stage: ZmodemStage::AwaitingFiles,
			wire_in: Vec::new(),
			awaiting_abort_sent: false,
			cancelled: false,
		}
	}

	/// 远端 `sz` 已握手，开始接收；`leftover` 是握手头之后的剩余字节。
	#[must_use]
	pub fn receiving(session: ReceiveSession, leftover: Vec<u8>) -> Self {
		Self {
			stage: ZmodemStage::Receiving(Box::new(session)),
			wire_in: leftover,
			awaiting_abort_sent: false,
			cancelled: false,
		}
	}

	/// 是否在等界面选要发送的文件。
	#[must_use]
	pub fn is_awaiting_files(&self) -> bool {
		matches!(self.stage, ZmodemStage::AwaitingFiles)
	}

	/// 是否在等界面操作（选要发送的文件）——此时不喂协议数据。
	///
	/// 接收方向不等界面：弹保存框的同时先把文件收进临时文件。
	#[must_use]
	pub fn is_awaiting_user(&self) -> bool {
		match &self.stage {
			ZmodemStage::AwaitingFiles => !self.cancelled,
			ZmodemStage::Receiving(_) | ZmodemStage::Sending(_) => false,
		}
	}

	/// 追加通道收到的协议字节（等用户期间直接丢弃）。
	pub fn push_wire(&mut self, data: &[u8]) {
		if !self.is_awaiting_user() {
			self.wire_in.extend_from_slice(data);
		}
	}

	/// 界面选完本地文件，开始发送。
	pub fn begin_send(&mut self, paths: &[PathBuf]) -> Result<(), String> {
		let session = SendSession::new(paths)?;
		self.stage = ZmodemStage::Sending(Box::new(session));
		Ok(())
	}

	/// 正在接收时返回接收会话，供界面回送保存路径。
	pub fn receiving_session_mut(&mut self) -> Option<&mut ReceiveSession> {
		match &mut self.stage {
			ZmodemStage::Receiving(session) => Some(session),
			ZmodemStage::AwaitingFiles | ZmodemStage::Sending(_) => None,
		}
	}

	/// 还压在缓冲里、尚未喂给协议引擎的输入字节数。
	#[must_use]
	pub fn pending_wire_len(&self) -> usize {
		self.wire_in.len()
	}

	/// 请求中止当前会话（发 CAN 序列并等待协议引擎报 Aborted）。
	pub fn abort(&mut self) {
		self.cancelled = true;
		match &mut self.stage {
			ZmodemStage::AwaitingFiles => {
				self.awaiting_abort_sent = false;
			},
			ZmodemStage::Sending(session) => session.abort(),
			ZmodemStage::Receiving(session) => session.abort(),
		}
	}

	/// 把缓存的输入喂给协议引擎。
	pub fn feed_wire(&mut self) -> Result<(), String> {
		if self.is_awaiting_user() {
			self.wire_in.clear();
			return Ok(());
		}
		loop {
			if self.wire_in.is_empty() {
				return Ok(());
			}
			let consumed = match &mut self.stage {
				ZmodemStage::AwaitingFiles => self.wire_in.len(),
				ZmodemStage::Sending(session) => session.feed_wire(&self.wire_in)?,
				ZmodemStage::Receiving(session) => session.feed_wire(&self.wire_in)?,
			};
			if consumed == 0 {
				return Ok(());
			}
			self.wire_in.drain(..consumed);
		}
	}

	/// 推进协议状态机一步。
	pub fn next_action(&mut self) -> Result<ZAction, String> {
		match &mut self.stage {
			ZmodemStage::AwaitingFiles => {
				if self.cancelled {
					if !self.awaiting_abort_sent {
						self.awaiting_abort_sent = true;
						return Ok(ZAction::WriteWire(abort_sequence()));
					}
					return Ok(ZAction::Event(ZEvent::Aborted));
				}
				Ok(ZAction::Idle)
			},
			ZmodemStage::Sending(session) => session.next_action(),
			ZmodemStage::Receiving(session) => session.next_action(),
		}
	}

	/// 协议字节已写出。
	pub fn wire_written(&mut self, n: usize) {
		match &mut self.stage {
			ZmodemStage::AwaitingFiles => {},
			ZmodemStage::Sending(session) => session.wire_written(n),
			ZmodemStage::Receiving(session) => session.wire_written(n),
		}
	}

	/// 对端长时间无数据时驱动重传。
	pub fn timeout(&mut self) -> Result<(), String> {
		match &mut self.stage {
			ZmodemStage::AwaitingFiles => Ok(()),
			ZmodemStage::Sending(session) => session.timeout(),
			ZmodemStage::Receiving(session) => session.timeout(),
		}
	}

	/// 当前进度对应的控制面事件。
	#[must_use]
	pub fn progress_event(&self) -> Option<LinkControlEvent> {
		let (direction, progress) = match &self.stage {
			ZmodemStage::AwaitingFiles => return None,
			ZmodemStage::Sending(session) => (ZmodemDirection::Send, session.progress()?),
			ZmodemStage::Receiving(session) => (ZmodemDirection::Receive, session.progress()?),
		};
		Some(LinkControlEvent::ZmodemProgress {
			direction,
			name: progress.name,
			transferred: progress.transferred,
			total: progress.total,
		})
	}

	/// 结果说明。
	#[must_use]
	pub fn summary(&self) -> String {
		if self.cancelled && matches!(self.stage, ZmodemStage::AwaitingFiles) {
			return "ZMODEM 发送已取消".to_string();
		}
		match &self.stage {
			ZmodemStage::AwaitingFiles => "ZMODEM 已取消".to_string(),
			ZmodemStage::Sending(session) => session.summary(),
			ZmodemStage::Receiving(session) => session.summary(),
		}
	}

	/// 会话结束后取走仍可能夹带的普通字节（通常是远端回来的 shell 提示符）。
	pub fn take_leftover(&mut self) -> Vec<u8> {
		let mut out = match &mut self.stage {
			ZmodemStage::Receiving(session) => session.take_leftover(),
			ZmodemStage::AwaitingFiles | ZmodemStage::Sending(_) => Vec::new(),
		};
		out.append(&mut self.wire_in);
		out
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn detector_finds_sz_and_rz_hex_headers() {
		// 真实 lrzsz 输出：rz 发 ZRINIT(01)，sz 发 ZRQINIT(00)
		let mut detector = ZmodemDetector::new();
		let rz = b"rz (lrz) waiting to receive.\r\n**\x18B0100000027fed4\r\nrest";
		let out = detector.feed(rz);
		assert_eq!(
			out.passthrough,
			b"rz (lrz) waiting to receive.\r\n".to_vec()
		);
		// 握手模式只吃掉前 7 字节头部，剩余的头字段/校验跟着留给协议引擎
		assert_eq!(
			out.handshake,
			Some((
				HandshakeRole::RemoteReceiver,
				b"00000027fed4\r\nrest".to_vec()
			))
		);

		let mut detector = ZmodemDetector::new();
		let sz = b"**\x18B00000000000000\r\nmore";
		let out = detector.feed(sz);
		assert!(out.passthrough.is_empty());
		assert_eq!(
			out.handshake,
			Some((
				HandshakeRole::RemoteSender,
				b"000000000000\r\nmore".to_vec()
			))
		);
	}

	#[test]
	fn detector_handles_chunk_boundaries() {
		let mut detector = ZmodemDetector::new();
		let mut displayed = Vec::new();
		let mut handshake = None;
		for chunk in [
			b"hello **".as_slice(),
			b"\x18B".as_slice(),
			b"01xyz".as_slice(),
		] {
			let out = detector.feed(chunk);
			displayed.extend_from_slice(&out.passthrough);
			if out.handshake.is_some() {
				handshake = out.handshake;
			}
		}
		assert_eq!(displayed, b"hello ".to_vec());
		assert_eq!(
			handshake,
			Some((HandshakeRole::RemoteReceiver, b"xyz".to_vec()))
		);
	}

	#[test]
	fn detector_holds_and_flushes_trailing_prefix() {
		let mut detector = ZmodemDetector::new();
		let out = detector.feed(b"price **");
		assert_eq!(out.passthrough, b"price ".to_vec());
		assert!(detector.has_pending());
		assert_eq!(detector.flush(), b"**".to_vec());
		assert!(!detector.has_pending());

		// 普通文本里孤立的 * 后面不是 \x18 时，下个字节就放行
		let mut detector = ZmodemDetector::new();
		let out = detector.feed(b"a*");
		assert_eq!(out.passthrough, b"a".to_vec());
		let out = detector.feed(b"b");
		assert_eq!(out.passthrough, b"*b".to_vec());
	}

	#[test]
	fn sanitize_remote_name_strips_paths_and_bad_chars() {
		assert_eq!(sanitize_remote_name(b"dir/sub/file.txt"), "file.txt");
		assert_eq!(sanitize_remote_name(b"..\\..\\evil.bin"), "evil.bin");
		assert_eq!(sanitize_remote_name(b"a<b>c:d.txt"), "abcd.txt");
		assert_eq!(sanitize_remote_name(b"../../"), "download.bin");
		assert_eq!(sanitize_remote_name(b""), "download.bin");
	}

	/// 用内存管道把我们的 SendSession 与 ReceiveSession 对跑一遍，
	/// 覆盖多文件、空文件、JSON 大小与取消。
	fn run_memory_transfer(files: &[PathBuf], dest_dir: &Path) -> Vec<PathBuf> {
		let mut send = SendSession::new(files).expect("创建发送端");
		let mut recv = ReceiveSession::new().expect("创建接收端");
		let mut to_recv: Vec<u8> = Vec::new();
		let mut to_send: Vec<u8> = Vec::new();
		let mut saved = Vec::new();
		let mut send_done = false;
		let mut recv_done = false;
		for _round in 0..100_000 {
			let mut progress = false;
			loop {
				let n = recv.feed_wire(&to_recv).expect("接收端喂数据");
				if n == 0 {
					break;
				}
				to_recv.drain(..n);
				progress = true;
			}
			loop {
				let n = send.feed_wire(&to_send).expect("发送端喂数据");
				if n == 0 {
					break;
				}
				to_send.drain(..n);
				progress = true;
			}
			match send.next_action().expect("发送端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					to_recv.extend_from_slice(&bytes);
					send.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => send_done = true,
				ZAction::Event(ZEvent::Aborted) => panic!("发送被意外中止"),
				ZAction::Event(_) => {},
				ZAction::Idle => {},
			}
			match recv.next_action().expect("接收端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					to_send.extend_from_slice(&bytes);
					recv.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::Offer { name, .. }) => {
					let path = dest_dir.join(&name);
					recv.set_save_target(&path).expect("设置保存路径");
					saved.push(path);
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => recv_done = true,
				ZAction::Event(ZEvent::Aborted) => panic!("接收被意外中止"),
				ZAction::Event(_) => {},
				ZAction::Idle => {},
			}
			if send_done && recv_done {
				return saved;
			}
			if !progress {
				panic!(
					"内存传输卡住：send_done={send_done} recv_done={recv_done} to_recv={} to_send={}",
					to_recv.len(),
					to_send.len()
				);
			}
		}
		panic!("内存传输轮次过多");
	}

	#[test]
	fn memory_transfer_roundtrips_multiple_files() {
		let tmp = tempfile::tempdir().expect("临时目录");
		let src = tmp.path().join("src");
		let dst = tmp.path().join("dst");
		std::fs::create_dir_all(&src).unwrap();
		std::fs::create_dir_all(&dst).unwrap();
		let a = src.join("a.txt");
		let b = src.join("中文 b.bin");
		let c = src.join("empty.txt");
		let data_a = b"hello zmodem\n".repeat(500);
		let data_b: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
		std::fs::write(&a, &data_a).unwrap();
		std::fs::write(&b, &data_b).unwrap();
		std::fs::write(&c, b"").unwrap();

		let saved = run_memory_transfer(&[a.clone(), b.clone(), c.clone()], &dst);
		assert_eq!(saved.len(), 3);
		let saved_names: Vec<String> = saved
			.iter()
			.map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
			.collect();
		assert_eq!(saved_names, vec!["a.txt", "中文 b.bin", "empty.txt"]);
		assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), data_a);
		assert_eq!(std::fs::read(dst.join("中文 b.bin")).unwrap(), data_b);
		assert_eq!(std::fs::read(dst.join("empty.txt")).unwrap(), b"");
	}

	/// 与真实 lrzsz 的 sz/rz 互通测试（本机装了 lrzsz 才跑，CI 没装则跳过）。
	/// 与真实 lrzsz 的 sz/rz 互通测试（本机装了 lrzsz 才跑，CI 没装则跳过）。
	#[cfg(unix)]
	#[test]
	fn real_lrzsz_roundtrip() {
		use std::io::{Read, Write};
		use std::process::{Command, Stdio};
		use std::sync::mpsc;
		use std::time::{Duration, Instant};

		fn have_lrzsz() -> bool {
			Command::new("sz")
				.arg("-V")
				.stdout(Stdio::null())
				.stderr(Stdio::null())
				.status()
				.is_ok() && Command::new("rz")
				.arg("-V")
				.stdout(Stdio::null())
				.stderr(Stdio::null())
				.status()
				.is_ok()
		}
		if !have_lrzsz() {
			eprintln!("跳过：本机未安装 lrzsz");
			return;
		}

		/// 把子进程 stdout 泵进 channel，避免死锁。
		fn spawn_reader(mut out: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
			let (tx, rx) = mpsc::channel::<Vec<u8>>();
			std::thread::spawn(move || {
				let mut buf = [0u8; 8192];
				loop {
					match out.read(&mut buf) {
						Ok(0) | Err(_) => break,
						Ok(n) => {
							if tx.send(buf[..n].to_vec()).is_err() {
								break;
							}
						},
					}
				}
			});
			rx
		}

		// ---- 本机作为接收端 ↔ 真实 sz ----
		let tmp = tempfile::tempdir().expect("临时目录");
		let remote_dir = tmp.path().join("remote");
		let local_dir = tmp.path().join("local");
		std::fs::create_dir_all(&remote_dir).unwrap();
		std::fs::create_dir_all(&local_dir).unwrap();
		let src_data: Vec<u8> = (0..=255u8).cycle().take(90_000).collect();
		std::fs::write(remote_dir.join("from_sz.bin"), &src_data).unwrap();

		let mut child = Command::new("sz")
			.arg("from_sz.bin")
			.current_dir(&remote_dir)
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.stderr(Stdio::null())
			.spawn()
			.expect("启动 sz 失败");
		let mut child_in = child.stdin.take().unwrap();
		let rx = spawn_reader(child.stdout.take().unwrap());

		let mut recv = ReceiveSession::new().expect("接收端");
		let dest = local_dir.join("from_sz.bin");
		let mut pending: Vec<u8> = Vec::new();
		let deadline = Instant::now() + Duration::from_secs(20);
		let mut done = false;
		while Instant::now() < deadline && !done {
			loop {
				match rx.try_recv() {
					Ok(chunk) => pending.extend_from_slice(&chunk),
					Err(mpsc::TryRecvError::Empty) => break,
					Err(mpsc::TryRecvError::Disconnected) => break,
				}
			}
			loop {
				let mut progressed = false;
				if !pending.is_empty() {
					let n = recv.feed_wire(&pending).expect("sz 数据解析");
					if n > 0 {
						pending.drain(..n);
						progressed = true;
					}
				}
				match recv.next_action().expect("接收端推进") {
					ZAction::WriteWire(bytes) => {
						let len = bytes.len();
						child_in.write_all(&bytes).expect("写 sz stdin");
						child_in.flush().ok();
						recv.wire_written(len);
						progressed = true;
					},
					ZAction::Event(ZEvent::Offer { name, size }) => {
						assert_eq!(name, "from_sz.bin");
						assert_eq!(size, Some(90_000));
						recv.set_save_target(&dest).expect("设置保存路径");
						progressed = true;
					},
					ZAction::Event(ZEvent::SessionCompleted) => {
						done = true;
						break;
					},
					ZAction::Event(ZEvent::Aborted) => panic!("接收被中止"),
					ZAction::Event(_) => {},
					ZAction::Idle => break,
				}
				if !progressed {
					break;
				}
			}
			if !done && let Ok(chunk) = rx.recv_timeout(Duration::from_millis(5)) {
				pending.extend_from_slice(&chunk);
			}
		}
		assert!(done, "与真实 sz 的接收会话超时");
		let _ = child.wait();
		assert_eq!(std::fs::read(&dest).expect("读接收文件"), src_data);

		// ---- 本机作为发送端 ↔ 真实 rz ----
		let local_send = tmp.path().join("to_rz.bin");
		let send_data: Vec<u8> = (0..=255u8).rev().cycle().take(70_000).collect();
		std::fs::write(&local_send, &send_data).unwrap();
		let recv_dir = tmp.path().join("rz-dest");
		std::fs::create_dir_all(&recv_dir).unwrap();
		let mut child = Command::new("rz")
			.arg("-y")
			.current_dir(&recv_dir)
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.stderr(Stdio::null())
			.spawn()
			.expect("启动 rz 失败");
		let mut child_in = child.stdin.take().unwrap();
		let rx = spawn_reader(child.stdout.take().unwrap());

		let mut send = SendSession::new(&[local_send]).expect("发送端");
		let mut pending: Vec<u8> = Vec::new();
		let deadline = Instant::now() + Duration::from_secs(20);
		let mut done = false;
		while Instant::now() < deadline && !done {
			loop {
				match rx.try_recv() {
					Ok(chunk) => pending.extend_from_slice(&chunk),
					Err(mpsc::TryRecvError::Empty) => break,
					Err(mpsc::TryRecvError::Disconnected) => break,
				}
			}
			loop {
				let mut progressed = false;
				if !pending.is_empty() {
					let n = send.feed_wire(&pending).expect("rz 数据解析");
					if n > 0 {
						pending.drain(..n);
						progressed = true;
					}
				}
				match send.next_action().expect("发送端推进") {
					ZAction::WriteWire(bytes) => {
						let len = bytes.len();
						child_in.write_all(&bytes).expect("写 rz stdin");
						child_in.flush().ok();
						send.wire_written(len);
						progressed = true;
					},
					ZAction::Event(ZEvent::SessionCompleted) => {
						done = true;
						break;
					},
					ZAction::Event(ZEvent::Aborted) => panic!("发送被中止"),
					ZAction::Event(_) => {},
					ZAction::Idle => break,
				}
				if !progressed {
					break;
				}
			}
			if !done && let Ok(chunk) = rx.recv_timeout(Duration::from_millis(5)) {
				pending.extend_from_slice(&chunk);
			}
		}
		assert!(done, "与真实 rz 的发送会话超时");
		let _ = child.wait();
		assert_eq!(
			std::fs::read(recv_dir.join("to_rz.bin")).expect("读 rz 落地文件"),
			send_data
		);
	}

	/// 对端丢了结尾的 "OO"（lrzsz 0.12.21 在 PTY 上退出时会 tcflush 冲掉）
	/// 时，接收端仍应正常结束，并把紧随其后的 shell 输出留给终端。
	#[test]
	fn receiver_finishes_when_peer_loses_oo_and_keeps_shell_prompt() {
		let tmp = tempfile::tempdir().expect("临时目录");
		let src = tmp.path().join("a.txt");
		std::fs::write(&src, b"hello oo").unwrap();
		let dest = tmp.path().join("saved.txt");

		let mut send = SendSession::new(&[src]).expect("发送端");
		let mut recv = ReceiveSession::new().expect("接收端");
		let mut to_recv: Vec<u8> = Vec::new();
		let mut to_send: Vec<u8> = Vec::new();
		let prompt = b"\x1b[?2004hroot@host:~# ";
		let mut dropped_oo = false;
		let mut send_done = false;
		let mut recv_done = false;
		for _round in 0..10_000 {
			let mut progress = false;
			loop {
				let n = recv.feed_wire(&to_recv).expect("接收端喂数据");
				if n == 0 {
					break;
				}
				to_recv.drain(..n);
				progress = true;
			}
			loop {
				let n = send.feed_wire(&to_send).expect("发送端喂数据");
				if n == 0 {
					break;
				}
				to_send.drain(..n);
				progress = true;
			}
			match send.next_action().expect("发送端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					if bytes.as_slice() == b"OO" {
						dropped_oo = true;
						to_recv.extend_from_slice(prompt);
					} else {
						to_recv.extend_from_slice(&bytes);
					}
					send.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => send_done = true,
				ZAction::Event(ZEvent::Aborted) => panic!("发送被意外中止"),
				_ => {},
			}
			match recv.next_action().expect("接收端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					to_send.extend_from_slice(&bytes);
					recv.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::Offer { .. }) => {
					recv.set_save_target(&dest).expect("设置保存路径");
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => recv_done = true,
				ZAction::Event(ZEvent::Aborted) => panic!("接收被意外中止"),
				_ => {},
			}
			if send_done && recv_done {
				break;
			}
			assert!(progress, "内存传输卡住");
		}
		assert!(dropped_oo, "应模拟丢掉了 OO");
		assert!(send_done && recv_done, "丢 OO 后接收端应正常结束");
		assert_eq!(
			recv.take_leftover(),
			prompt.to_vec(),
			"shell 输出应保留给终端"
		);
		assert_eq!(std::fs::read(&dest).unwrap(), b"hello oo");
	}

	/// 丢 OO 且后面没有任何 shell 输出时，靠超时宽限也能收尾，不能无限重发 ZFIN。
	#[test]
	fn receiver_completes_after_finish_grace_without_oo() {
		use std::time::Duration;

		let tmp = tempfile::tempdir().expect("临时目录");
		let src = tmp.path().join("a.txt");
		std::fs::write(&src, b"grace").unwrap();
		let dest = tmp.path().join("saved.txt");

		let mut send = SendSession::new(&[src]).expect("发送端");
		let mut recv = ReceiveSession::new().expect("接收端");
		let mut to_recv: Vec<u8> = Vec::new();
		let mut to_send: Vec<u8> = Vec::new();
		let mut send_done = false;
		for _round in 0..10_000 {
			let mut progress = false;
			loop {
				let n = recv.feed_wire(&to_recv).expect("接收端喂数据");
				if n == 0 {
					break;
				}
				to_recv.drain(..n);
				progress = true;
			}
			loop {
				let n = send.feed_wire(&to_send).expect("发送端喂数据");
				if n == 0 {
					break;
				}
				to_send.drain(..n);
				progress = true;
			}
			match send.next_action().expect("发送端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					if bytes.as_slice() != b"OO" {
						to_recv.extend_from_slice(&bytes);
					}
					send.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => send_done = true,
				ZAction::Event(ZEvent::Aborted) => panic!("发送被意外中止"),
				_ => {},
			}
			match recv.next_action().expect("接收端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					to_send.extend_from_slice(&bytes);
					recv.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::Offer { .. }) => {
					recv.set_save_target(&dest).expect("设置保存路径");
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => {
					panic!("还没到超时宽限就结束了")
				},
				ZAction::Event(ZEvent::Aborted) => panic!("接收被意外中止"),
				_ => {},
			}
			if send_done && to_recv.is_empty() {
				break;
			}
			assert!(progress, "内存传输卡住");
		}
		// 宽限时间没到：仍不应结束
		assert_eq!(recv.next_action().unwrap(), ZAction::Idle);
		recv.timeout().expect("超时处理");
		assert_eq!(recv.next_action().unwrap(), ZAction::Idle);
		std::thread::sleep(Duration::from_millis(350));
		recv.timeout().expect("超时处理");
		assert_eq!(
			recv.next_action().unwrap(),
			ZAction::Event(ZEvent::SessionCompleted)
		);
		assert_eq!(std::fs::read(&dest).unwrap(), b"grace");
	}

	/// 用户在保存框停留再久也不阻塞协议：目标路径可以在协议结束后才给。
	#[test]
	fn save_target_can_be_set_after_protocol_completes() {
		let tmp = tempfile::tempdir().expect("临时目录");
		let src = tmp.path().join("a.txt");
		let data = b"delayed save".repeat(100);
		std::fs::write(&src, &data).unwrap();
		let dest = tmp.path().join("saved.txt");

		let mut send = SendSession::new(&[src]).expect("发送端");
		let mut recv = ReceiveSession::new().expect("接收端");
		let mut to_recv: Vec<u8> = Vec::new();
		let mut to_send: Vec<u8> = Vec::new();
		let mut send_done = false;
		for _round in 0..100_000 {
			let mut progress = false;
			loop {
				let n = recv.feed_wire(&to_recv).expect("接收端喂数据");
				if n == 0 {
					break;
				}
				to_recv.drain(..n);
				progress = true;
			}
			loop {
				let n = send.feed_wire(&to_send).expect("发送端喂数据");
				if n == 0 {
					break;
				}
				to_send.drain(..n);
				progress = true;
			}
			match send.next_action().expect("发送端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					to_recv.extend_from_slice(&bytes);
					send.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => send_done = true,
				ZAction::Event(ZEvent::Aborted) => panic!("发送被意外中止"),
				_ => {},
			}
			match recv.next_action().expect("接收端推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					to_send.extend_from_slice(&bytes);
					recv.wire_written(len);
					progress = true;
				},
				ZAction::Event(ZEvent::SessionCompleted) => {
					panic!("用户还没选保存位置就不应该结束")
				},
				ZAction::Event(ZEvent::Aborted) => panic!("接收被意外中止"),
				_ => {},
			}
			if send_done && to_recv.is_empty() {
				break;
			}
			assert!(progress, "内存传输卡住");
		}
		assert!(send_done);
		assert_eq!(recv.pending_save_count(), 1);
		assert_eq!(
			recv.next_action().unwrap(),
			ZAction::Idle,
			"等用户选路径期间不算结束"
		);
		assert!(!dest.exists(), "用户没选路径前不能出现目标文件");

		recv.set_save_target(&dest).expect("设置保存路径");
		assert_eq!(std::fs::read(&dest).unwrap(), data);
		assert_eq!(
			recv.next_action().unwrap(),
			ZAction::Event(ZEvent::SessionCompleted)
		);
		assert_eq!(recv.pending_save_count(), 0);
	}

	#[test]
	fn abort_sends_can_sequence() {
		let tmp = tempfile::tempdir().expect("临时目录");
		let file = tmp.path().join("x.txt");
		std::fs::write(&file, b"abc").unwrap();
		let mut send = SendSession::new(&[file]).expect("创建发送端");
		send.abort();
		let mut wire = Vec::new();
		for _ in 0..20 {
			match send.next_action().expect("推进") {
				ZAction::WriteWire(bytes) => {
					let len = bytes.len();
					wire.extend_from_slice(&bytes);
					send.wire_written(len);
				},
				ZAction::Event(ZEvent::Aborted) => return,
				ZAction::Event(_) | ZAction::Idle => {},
			}
		}
		panic!("中止后没收到 Aborted 事件，已写线路字节 {wire:?}");
	}
}
