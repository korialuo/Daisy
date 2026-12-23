//! 通过 GitHub Release 自我更新：检查 → 下载校验 → 替换 → 重启。
//!
//! ## 流程
//!
//! ```text
//! 启动后延迟一次（有 12 小时缓存）/ 设置里手动点
//!   └─ GET /repos/korialuo/Daisy/releases/latest
//!        └─ tag 转版本号与 APP_VERSION 比较 → 有新版本才继续
//!             └─ 按平台 + 架构挑资产（macOS：.dmg；Windows x64：-windows-x64.zip；Windows ARM64：-windows-arm64.zip）
//!                  └─ 下载到临时目录，按 API 给的 digest 校验 sha256
//!                       └─ 替换安装文件 → 拉起新进程 → 旧进程正常退出
//! ```
//!
//! ## 为什么这样收口
//!
//! - 公开仓库只有维护者能发 release，资产与 `digest` 都从同一个 HTTPS
//!   响应里拿到，不必另发校验文件；下载完仍要自己核一遍 sha256，因为
//!   macOS 侧没有 Gatekeeper 兜底（curl/HTTPS 下载的文件不带 quarantine）。
//! - 检查放在专用后台线程（[`Updater`]），egui 主线程只收事件、画状态。
//! - 失败要静默：自动检查失败不弹任何东西，只在设置页留一行说明。
//!
//! ## 两端的「替换」不一样
//!
//! - **macOS**：dmg 挂载后 `ditto` 拷出新的 `.app`，把旧包改名、新包换到原位
//!   （运行中的 bundle 可以整体改名，进程继续用旧 inode）。只换二进制会破坏
//!   ad-hoc 签名，所以必须整包替换。若正从只读位置运行（dmg 挂载点 /
//!   App Translocation 的随机目录）则放弃自动安装，把 dmg 路径告诉用户。
//! - **Windows**：运行中的 exe 不能覆盖但可以同卷改名；改名后把新文件拷进去，
//!   再拉起新 exe（带上 `DAISY_WAIT_FOR_PID`，等旧进程退出后再开库，避免
//!   两个实例抢数据库）。旧 exe 在下次启动时清掉。

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

use daisy_core::APP_VERSION;

/// 仓库地址（对外公开的那一份）。
const API_URL: &str = "https://api.github.com/repos/korialuo/Daisy/releases/latest";
/// GitHub API 要求带 User-Agent，否则直接 403。
const USER_AGENT: &str = concat!("Daisy/", env!("CARGO_PKG_VERSION"));

/// 自动检查的最短间隔：12 小时内重复启动不联网。
pub const CHECK_TTL: Duration = Duration::from_secs(12 * 3600);
/// 启动后多久才自动检查：别和首屏、扫描字体抢时间。
pub const AUTO_CHECK_DELAY: Duration = Duration::from_secs(5);

/// 检查接口只是一个小 JSON，超时收紧；下载单独放宽。
const API_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

// ==================== 版本号 ====================

/// 三段式版本号（`主.次.修订`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
	pub major: u64,
	pub minor: u64,
	pub patch: u64,
}

impl Version {
	/// 解析 `"v0.4.0"` / `"0.4.0-rc1"` / `"0.4.0+build"`。
	///
	/// 容忍前导 `v` 与预发布/构建后缀，但核心必须是三段数字——
	/// 解析不了就返回 `None`，调用方按「不是新版本」处理，不会误报。
	#[must_use]
	pub fn parse(text: &str) -> Option<Self> {
		let text = text.trim();
		let text = text
			.strip_prefix('v')
			.or_else(|| text.strip_prefix('V'))
			.unwrap_or(text);
		let core = text.split(['-', '+']).next()?;
		let mut parts = core.split('.');
		let major = parts.next()?.parse().ok()?;
		let minor = parts.next()?.parse().ok()?;
		let patch = parts.next()?.parse().ok()?;
		if parts.next().is_some() {
			return None;
		}
		Some(Self {
			major,
			minor,
			patch,
		})
	}

	/// 比 `current` 新吗。`current` 解析不了时一律算「不是更新」。
	#[must_use]
	pub fn is_newer_than(&self, current: &str) -> bool {
		Self::parse(current).is_some_and(|cur| *self > cur)
	}
}

// ==================== Release 数据 ====================

/// 一个 release 资产（安装包）。
#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
	pub name: String,
	pub url: String,
	/// 字节数。下载进度用它当分母。
	pub size: u64,
	/// GitHub 给的 `sha256:...` digest，小写十六进制（不含前缀）。
	pub sha256: Option<String>,
}

/// 从 `/releases/latest` 解析出来的信息。
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
	/// 版本号（tag 去掉前导 `v`），如 `0.4.0`。
	pub version: String,
	/// 原始 tag。
	pub tag: String,
	/// 发布说明（Markdown 原文）。
	pub notes: String,
	/// 本平台对应的安装包。
	pub asset: Asset,
}

/// 运行平台（系统 + 架构）。更新时按它挑安装包。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
	/// macOS（安装包是 dmg）。
	MacOs,
	/// Windows x64（`…-windows-x64.zip`）。
	WindowsX64,
	/// Windows on ARM（`…-windows-arm64.zip`）。
	WindowsArm64,
}

/// 当前运行的平台。
///
/// 架构是**编译期**就定死的：同一个 exe 不可能既是 x64 又是 ARM64，
/// 所以直接用 `cfg!` 取值即可，不必运行时探测 PE 头。
fn current_platform() -> Option<Platform> {
	if cfg!(target_os = "macos") {
		Some(Platform::MacOs)
	} else if cfg!(target_os = "windows") {
		if cfg!(target_arch = "aarch64") {
			Some(Platform::WindowsArm64)
		} else {
			Some(Platform::WindowsX64)
		}
	} else {
		None
	}
}

/// 该平台对应的资产名后缀。
fn platform_asset_suffix(platform: Platform) -> &'static str {
	match platform {
		Platform::MacOs => ".dmg",
		Platform::WindowsX64 => "-windows-x64.zip",
		Platform::WindowsArm64 => "-windows-arm64.zip",
	}
}

/// 这个资产是不是该平台用的。
///
/// 架构也要对上：Windows on ARM 上装 x64 的包虽然能靠模拟跑起来，
/// 但那是「能跑」不是「该装」——原生 ARM64 包才是这台机器该拿的。
fn asset_matches_for(platform: Option<Platform>, name: &str) -> bool {
	let Some(platform) = platform else {
		return false;
	};
	let lower = name.to_ascii_lowercase();
	lower.ends_with(platform_asset_suffix(platform))
}

/// 当前平台的资产名后缀（报错时告诉用户在找什么）。
fn asset_hint(platform: Option<Platform>) -> &'static str {
	match platform {
		Some(platform) => platform_asset_suffix(platform),
		None => "当前平台没有对应安装包",
	}
}

/// 解析 `/releases/latest` 的 JSON。
///
/// 抽成纯函数是为了能直接测各种坏数据（草稿、预发布、缺资产、缺校验值）。
pub fn parse_release(json: &Value) -> Result<Release, String> {
	parse_release_for(json, current_platform())
}

/// 按指定平台解析 release（单测用；线上走 [`parse_release`]）。
fn parse_release_for(json: &Value, platform: Option<Platform>) -> Result<Release, String> {
	if json.get("draft").and_then(Value::as_bool).unwrap_or(false) {
		return Err("最新 release 还是草稿".to_string());
	}
	if json
		.get("prerelease")
		.and_then(Value::as_bool)
		.unwrap_or(false)
	{
		return Err("最新 release 是预发布版本".to_string());
	}
	let tag = json
		.get("tag_name")
		.and_then(Value::as_str)
		.ok_or_else(|| "release 数据里没有 tag_name".to_string())?;
	let version = tag.trim().trim_start_matches(['v', 'V']).to_string();
	if Version::parse(&version).is_none() {
		return Err(format!("无法识别的版本号：{tag}"));
	}
	let notes = json
		.get("body")
		.and_then(Value::as_str)
		.unwrap_or("")
		.trim()
		.to_string();
	let assets = json
		.get("assets")
		.and_then(Value::as_array)
		.ok_or_else(|| "release 数据里没有 assets".to_string())?;

	let mut found = None;
	for asset in assets {
		let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
		if !asset_matches_for(platform, name) {
			continue;
		}
		let url = asset
			.get("browser_download_url")
			.and_then(Value::as_str)
			.ok_or_else(|| "资产缺少下载地址".to_string())?
			.to_string();
		let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
		let sha256 = asset
			.get("digest")
			.and_then(Value::as_str)
			.and_then(|digest| digest.strip_prefix("sha256:"))
			.map(|hex| hex.trim().to_ascii_lowercase());
		found = Some(Asset {
			name: name.to_string(),
			url,
			size,
			sha256,
		});
		break;
	}
	let asset = found.ok_or_else(|| {
		format!(
			"release {tag} 里没有适合本平台的安装包（{}）",
			asset_hint(platform)
		)
	})?;
	Ok(Release {
		version,
		tag: tag.to_string(),
		notes,
		asset,
	})
}

// ==================== 状态 / 事件 ====================

/// 更新流程对界面暴露的阶段。
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
	/// 还没检查过。
	Idle,
	/// 正在查询最新版本。
	Checking,
	/// 已是最新。
	UpToDate,
	/// 发现新版本，等用户点「下载」。
	Available(Release),
	/// 正在下载。
	Downloading {
		version: String,
		done: u64,
		total: u64,
	},
	/// 已下载并校验通过，等用户点「重启更新」。
	Ready(Release),
	/// 正在替换安装文件。
	Installing,
	/// 出错（检查失败、下载中断、校验不过、替换失败……）。
	Failed(String),
}

/// 后台线程送回界面的事件。
#[derive(Debug)]
pub enum Event {
	Checking,
	UpToDate,
	Available(Release),
	Progress {
		done: u64,
		total: u64,
	},
	Ready(Release),
	Installing,
	Failed(String),
	/// 文件已经替换完、新进程已拉起：界面该正常退出让位了。
	Installed,
}

/// 发给后台线程的指令。
enum Command {
	Check,
	Download,
	Install,
}

/// 更新器：一个专属后台线程 + 两条通道。
///
/// 所有网络与文件操作都在线程里做，界面每帧只 `drain()` 事件。
pub struct Updater {
	commands: Sender<Command>,
	events: Receiver<Event>,
}

impl Updater {
	/// 起更新线程。`data_dir` 只用来放检查缓存文件。
	pub fn new(data_dir: PathBuf) -> Self {
		let (command_tx, command_rx) = mpsc::channel();
		let (event_tx, event_rx) = mpsc::channel();
		// 线程起不来时通道两端失联：界面发指令静默失败，不影响主功能
		let _ = std::thread::Builder::new()
			.name("daisy-update".to_string())
			.spawn(move || worker(data_dir, command_rx, event_tx));
		Self {
			commands: command_tx,
			events: event_rx,
		}
	}

	/// 查询最新版本（无视缓存）。
	pub fn check(&self) {
		let _ = self.commands.send(Command::Check);
	}

	/// 下载当前已发现的新版本。
	pub fn download(&self) {
		let _ = self.commands.send(Command::Download);
	}

	/// 用已下载好的安装包替换并重启。
	pub fn install(&self) {
		let _ = self.commands.send(Command::Install);
	}

	/// 取走已到达的事件（不阻塞）。
	pub fn drain(&self) -> Vec<Event> {
		self.events.try_iter().collect()
	}
}

/// 后台线程主体：串行处理指令，网络与文件 IO 都在这里。
fn worker(data_dir: PathBuf, commands: Receiver<Command>, events: Sender<Event>) {
	let mut available: Option<Release> = None;
	let mut staged: Option<(Release, PathBuf)> = None;

	while let Ok(command) = commands.recv() {
		// 任何一步 panic 都不能让界面永远停在「正在检查…」：兜住它，
		// 回一条失败事件，线程继续接下一单
		let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
			run_command(command, &data_dir, &events, &mut available, &mut staged);
		}));
		if outcome.is_err() {
			tracing::error!("[更新] 更新线程内部错误（panic），已转为失败状态");
			let _ = events.send(Event::Failed("更新模块内部错误，详见日志".to_string()));
		}
	}
}

/// 处理单条指令。
fn run_command(
	command: Command,
	data_dir: &Path,
	events: &Sender<Event>,
	available: &mut Option<Release>,
	staged: &mut Option<(Release, PathBuf)>,
) {
	match command {
		Command::Check => {
			let _ = events.send(Event::Checking);
			match fetch_latest() {
				Ok(release) => {
					write_cache(data_dir, &release.version);
					if release.version_as_version().is_newer_than(APP_VERSION) {
						tracing::info!(
							"[更新] 发现新版本 {}（当前 v{APP_VERSION}），资产 {}（{} 字节）",
							release.version,
							release.asset.name,
							release.asset.size
						);
						*available = Some(release.clone());
						let _ = events.send(Event::Available(release));
					} else {
						tracing::info!(
							"[更新] 已是最新：远端 {}，当前 v{APP_VERSION}",
							release.version
						);
						*available = None;
						let _ = events.send(Event::UpToDate);
					}
				},
				Err(message) => {
					tracing::warn!("[更新] 检查失败：{message}");
					let _ = events.send(Event::Failed(message));
				},
			}
		},
		Command::Download => {
			let Some(release) = available.clone() else {
				let _ = events.send(Event::Failed("没有可下载的新版本".to_string()));
				return;
			};
			match download(&release, &update_dir(), events) {
				Ok(path) => {
					tracing::info!("[更新] {} 已下载并校验通过", release.asset.name);
					*staged = Some((release.clone(), path));
					let _ = events.send(Event::Ready(release));
				},
				Err(message) => {
					tracing::warn!("[更新] 下载失败：{message}");
					let _ = events.send(Event::Failed(message));
				},
			}
		},
		Command::Install => {
			let Some((release, path)) = staged.clone() else {
				let _ = events.send(Event::Failed("新版本还没下载完".to_string()));
				return;
			};
			let _ = events.send(Event::Installing);
			match install::apply(&release, &path) {
				Ok(()) => {
					tracing::info!("[更新] 已替换为 v{}，新进程已拉起", release.version);
					let _ = events.send(Event::Installed);
				},
				Err(message) => {
					tracing::warn!("[更新] 安装失败：{message}");
					let _ = events.send(Event::Failed(message));
				},
			}
		},
	}
}

impl Release {
	/// 把 `version` 解析成 [`Version`]（解析不了返回 0.0.0）。
	fn version_as_version(&self) -> Version {
		Version::parse(&self.version).unwrap_or(Version {
			major: 0,
			minor: 0,
			patch: 0,
		})
	}
}

// ==================== 检查 ====================

/// 建一个用系统 TLS 栈的 ureq agent（macOS Security.framework / Windows
/// SChannel）。ureq 的 TLS provider 默认是 Rustls，用 native-tls 必须显式选。
fn agent() -> ureq::Agent {
	use ureq::tls::{TlsConfig, TlsProvider};
	let config = ureq::config::Config::builder()
		.tls_config(
			TlsConfig::builder()
				.provider(TlsProvider::NativeTls)
				.build(),
		)
		.build();
	ureq::Agent::new_with_config(config)
}

/// 查询 GitHub 上最新正式版的 release 信息。
///
/// `DAISY_UPDATE_API` 是给开发与自动化测试用的覆盖口（指向本地假服务）。
fn fetch_latest() -> Result<Release, String> {
	let url = std::env::var("DAISY_UPDATE_API")
		.ok()
		.filter(|value| !value.trim().is_empty())
		.unwrap_or_else(|| API_URL.to_string());
	let mut response = agent()
		.get(&url)
		.header("User-Agent", USER_AGENT)
		.header("Accept", "application/vnd.github+json")
		.config()
		.timeout_global(Some(API_TIMEOUT))
		.build()
		.call()
		.map_err(|error| format!("连接 GitHub 失败：{error}"))?;
	let json: Value = response
		.body_mut()
		.read_json()
		.map_err(|error| format!("解析 release 数据失败：{error}"))?;
	parse_release(&json)
}

// ==================== 检查缓存 ====================

/// 缓存文件放在数据目录下：两行，第一行是上次检查时刻（Unix 秒），
/// 第二行是当时看到的最新版本。
fn cache_file(data_dir: &Path) -> PathBuf {
	data_dir.join("update-check.txt")
}

/// 现在距 1970 年的秒数。
#[must_use]
pub fn now_secs() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|elapsed| elapsed.as_secs())
		.unwrap_or(0)
}

/// 缓存还新鲜吗。
///
/// 新鲜且缓存里的版本不比当前新 → 不必联网；缓存里的版本比当前新
/// （上次发现了新版但没装）→ 仍然要联网拿资产地址。
#[must_use]
pub fn cache_is_fresh(data_dir: &Path, now: u64) -> bool {
	let Ok(text) = fs::read_to_string(cache_file(data_dir)) else {
		return false;
	};
	let mut lines = text.lines();
	let checked = lines
		.next()
		.and_then(|line| line.trim().parse::<u64>().ok());
	let latest = lines.next().map(str::trim).unwrap_or("");
	let Some(checked) = checked else {
		return false;
	};
	if now.saturating_sub(checked) > CHECK_TTL.as_secs() {
		return false;
	}
	!Version::parse(latest).is_some_and(|version| version.is_newer_than(APP_VERSION))
}

/// 记下这次检查的结果。写失败不影响功能（下次重查）。
fn write_cache(data_dir: &Path, latest: &str) {
	let _ = fs::create_dir_all(data_dir);
	let _ = fs::write(cache_file(data_dir), format!("{}\n{latest}\n", now_secs()));
}

// ==================== 下载与校验 ====================

/// 更新文件落脚处（下载的安装包、解压暂存）。
fn update_dir() -> PathBuf {
	std::env::temp_dir().join("daisy-update")
}

/// 下载进度文案：`42%`，总长未知时只报已收多少 MB。
#[must_use]
pub fn progress_text(done: u64, total: u64) -> String {
	if total > 0 {
		format!("{:.0}%", done.min(total) as f64 / total as f64 * 100.0)
	} else {
		format!("{:.1} MB", done as f64 / 1_000_000.0)
	}
}

/// 下载资产到 `dir`，边下边算 sha256，下完核对。
///
/// 校验值必须存在：GitHub 给新上传的资产都会算 digest，旧资产也有；
/// 缺了就拒绝自动安装——没有校验就无从判断下到的是不是完整、正确的包。
fn download(release: &Release, dir: &Path, events: &Sender<Event>) -> Result<PathBuf, String> {
	let Some(expected) = release.asset.sha256.as_deref() else {
		return Err("发布资产缺少 sha256 校验值，无法验证完整性".to_string());
	};
	fs::create_dir_all(dir).map_err(|error| format!("创建更新目录失败：{error}"))?;
	let path = dir.join(&release.asset.name);
	let _ = fs::remove_file(&path);

	let mut response = agent()
		.get(&release.asset.url)
		.header("User-Agent", USER_AGENT)
		.config()
		.timeout_global(Some(DOWNLOAD_TIMEOUT))
		.build()
		.call()
		.map_err(|error| format!("下载失败：{error}"))?;
	let total = match response.body().content_length() {
		Some(length) if length > 0 => length,
		_ => release.asset.size,
	};
	let _ = events.send(Event::Progress { done: 0, total });

	let mut reader = response.body_mut().as_reader();
	let mut file = fs::File::create(&path).map_err(|error| format!("写临时文件失败：{error}"))?;
	let mut hasher = Sha256::new();
	let mut buffer = vec![0_u8; 64 * 1024];
	let mut done: u64 = 0;
	let mut last_emit = Instant::now();
	loop {
		let read = reader
			.read(&mut buffer)
			.map_err(|error| format!("下载中断：{error}"))?;
		if read == 0 {
			break;
		}
		file.write_all(&buffer[..read])
			.map_err(|error| format!("写入更新包失败：{error}"))?;
		hasher.update(&buffer[..read]);
		done += read as u64;
		if last_emit.elapsed() >= Duration::from_millis(120) {
			let _ = events.send(Event::Progress { done, total });
			last_emit = Instant::now();
		}
	}
	let _ = file.flush();
	drop(file);
	if total > 0 && done != total {
		let _ = fs::remove_file(&path);
		return Err(format!("下载不完整：收到 {done} / {total} 字节"));
	}
	let _ = events.send(Event::Progress { done, total });

	let actual = hasher
		.finalize()
		.iter()
		.map(|b| format!("{b:02x}"))
		.collect::<String>();
	if actual != expected {
		let _ = fs::remove_file(&path);
		return Err(format!(
			"校验失败（sha256 不匹配）：期望 {expected}，实际 {actual}"
		));
	}
	Ok(path)
}

// ==================== 平台安装 ====================

/// 把下载好的 zip 解到 `dest`（只许平铺文件，防路径穿越）。
#[cfg_attr(not(windows), allow(dead_code))]
fn extract_zip(archive: &Path, dest: &Path) -> Result<(), String> {
	let file = fs::File::open(archive).map_err(|error| format!("打开更新包失败：{error}"))?;
	let mut zip = zip::ZipArchive::new(file).map_err(|error| format!("解析更新包失败：{error}"))?;
	fs::create_dir_all(dest).map_err(|error| format!("创建暂存目录失败：{error}"))?;
	for index in 0..zip.len() {
		let mut entry = zip
			.by_index(index)
			.map_err(|error| format!("读取更新包条目失败：{error}"))?;
		if entry.is_dir() {
			continue;
		}
		// `enclosed_name` 会拒绝绝对路径与 `..`，防 zip-slip
		let Some(name) = entry.enclosed_name() else {
			continue;
		};
		let Some(file_name) = name.file_name() else {
			continue;
		};
		let target = dest.join(file_name);
		let mut out =
			fs::File::create(&target).map_err(|error| format!("写暂存文件失败：{error}"))?;
		std::io::copy(&mut entry, &mut out).map_err(|error| format!("解压失败：{error}"))?;
	}
	Ok(())
}

#[cfg(target_os = "macos")]
mod install {
	//! macOS：挂载 dmg → `ditto` 整包拷出 → 旧包改名、新包换位 → 重开。

	use super::Release;
	use std::fs;
	use std::path::{Path, PathBuf};
	use std::process::Command;

	/// 替换安装并拉起新进程。
	pub fn apply(release: &Release, archive: &Path) -> Result<(), String> {
		let exe =
			std::env::current_exe().map_err(|error| format!("找不到当前可执行文件：{error}"))?;
		let bundle = bundle_root(&exe).ok_or_else(|| {
			format!(
				"当前不是从 .app 包内运行（{}），无法自动替换。新版本已下载到 {}，请手动安装。",
				exe.display(),
				archive.display()
			)
		})?;
		let parent = bundle
			.parent()
			.ok_or_else(|| "找不到 .app 所在目录".to_string())?
			.to_path_buf();
		// 只读位置：dmg 挂载点，或 macOS 的 App Translocation 随机目录
		if parent.starts_with("/Volumes") || bundle.to_string_lossy().contains("/AppTranslocation/")
		{
			return Err(format!(
				"Daisy 正从只读位置运行（{}），无法自动替换。新版本已下载到 {}，请打开它并把 Daisy 拖进「应用程序」。",
				bundle.display(),
				archive.display()
			));
		}

		let mount = super::update_dir().join("mnt");
		let _ = fs::remove_dir_all(&mount);
		fs::create_dir_all(&mount).map_err(|error| format!("创建挂载点失败：{error}"))?;
		let attach = Command::new("/usr/bin/hdiutil")
			.args([
				"attach",
				"-nobrowse",
				"-readonly",
				"-noautoopen",
				"-mountpoint",
			])
			.arg(&mount)
			.arg(archive)
			.output()
			.map_err(|error| format!("调用 hdiutil 失败：{error}"))?;
		if !attach.status.success() {
			let _ = fs::remove_dir_all(&mount);
			return Err(format!(
				"挂载安装包失败：{}",
				String::from_utf8_lossy(&attach.stderr).trim()
			));
		}

		let result = swap_from_mount(&mount, &bundle, release);

		let _ = Command::new("/usr/bin/hdiutil")
			.args(["detach", "-quiet"])
			.arg(&mount)
			.status();
		let _ = fs::remove_dir_all(&mount);

		result?;

		// 拉起一个短暂延迟的壳：等旧进程自己收尾退出（正常关窗流程），再开新包。
		// 路径作为 `$0` 传进去，避免拼 shell 引号。
		let bundle_arg = bundle.to_string_lossy().into_owned();
		Command::new("/bin/sh")
			.args(["-c", "sleep 2; exec /usr/bin/open -n \"$0\"", &bundle_arg])
			.spawn()
			.map_err(|error| format!("启动新版本失败：{error}"))?;
		Ok(())
	}

	/// 从刚挂载的 dmg 里换掉 `bundle`。
	fn swap_from_mount(mount: &Path, bundle: &Path, release: &Release) -> Result<(), String> {
		let source = mount.join("Daisy.app");
		if !source.is_dir() {
			return Err("安装包里没有 Daisy.app".to_string());
		}
		// 核对包内版本号：防下错包、也防资产传错版本
		let plist = fs::read_to_string(source.join("Contents/Info.plist"))
			.map_err(|error| format!("读不到新版本的 Info.plist：{error}"))?;
		let found = plist_version(&plist);
		if found.as_deref() != Some(release.version.as_str()) {
			return Err(format!(
				"安装包版本（{}）与发布版本（{}）对不上，已中止更新",
				found.as_deref().unwrap_or("未知"),
				release.version
			));
		}

		let staged = sibling(bundle, "new");
		let old = sibling(bundle, "old");
		let _ = fs::remove_dir_all(&staged);
		let _ = fs::remove_dir_all(&old);

		// `ditto` 而不是 `cp -R`：保住扩展属性与签名附加信息
		let copy = Command::new("/usr/bin/ditto")
			.arg(&source)
			.arg(&staged)
			.output()
			.map_err(|error| {
				let _ = fs::remove_dir_all(&staged);
				format!("拷贝新版本失败：{error}")
			})?;
		if !copy.status.success() {
			let _ = fs::remove_dir_all(&staged);
			return Err(format!(
				"拷贝新版本失败：{}",
				String::from_utf8_lossy(&copy.stderr).trim()
			));
		}

		// 运行中的 bundle 可以整体改名，随后把新包换到原位
		fs::rename(bundle, &old).map_err(|error| {
			let _ = fs::remove_dir_all(&staged);
			format!("替换应用失败（无法移走旧版本）：{error}")
		})?;
		if let Err(error) = fs::rename(&staged, bundle) {
			let _ = fs::rename(&old, bundle);
			let _ = fs::remove_dir_all(&staged);
			return Err(format!("替换应用失败：{error}"));
		}
		// 旧包已不再被占用，删掉；删不掉也只是留一份副本
		let _ = fs::remove_dir_all(&old);
		Ok(())
	}

	/// 从可执行文件路径推出 `.app` 包根目录。
	///
	/// 只认标准布局 `X.app/Contents/MacOS/<bin>`，其它形态返回 `None`
	/// （由调用方提示手动安装）。
	#[must_use]
	fn bundle_root(exe: &Path) -> Option<PathBuf> {
		let macos = exe.parent()?;
		if macos.file_name()? != "MacOS" {
			return None;
		}
		let contents = macos.parent()?;
		if contents.file_name()? != "Contents" {
			return None;
		}
		let bundle = contents.parent()?;
		if bundle.extension()? != "app" {
			return None;
		}
		Some(bundle.to_path_buf())
	}

	/// `.app` 包的兄弟临时路径：`Daisy.app` → `.Daisy.app.new`。
	fn sibling(bundle: &Path, tag: &str) -> PathBuf {
		let name = bundle
			.file_name()
			.map(|name| name.to_string_lossy().into_owned())
			.unwrap_or_else(|| "Daisy.app".to_string());
		bundle
			.parent()
			.unwrap_or_else(|| Path::new("."))
			.join(format!(".{name}.{tag}"))
	}

	/// 从 Info.plist 文本里读 `CFBundleShortVersionString`。
	///
	/// Info.plist 是我们自己脚本写的 XML，直接找 key 后面的 `<string>` 即可，
	/// 不必引 plist 解析库。
	#[must_use]
	fn plist_version(plist: &str) -> Option<String> {
		let after_key = plist
			.split("<key>CFBundleShortVersionString</key>")
			.nth(1)?;
		let after_open = after_key.split("<string>").nth(1)?;
		let value = after_open.split("</string>").next()?;
		Some(value.trim().to_string())
	}

	#[cfg(test)]
	mod tests {
		use super::*;

		#[test]
		fn bundle_root_requires_standard_layout() {
			assert_eq!(
				bundle_root(Path::new(
					"/Applications/Daisy.app/Contents/MacOS/daisy-app"
				)),
				Some(PathBuf::from("/Applications/Daisy.app"))
			);
			// 裸二进制、Resources 下的、不是 .app 的都不认
			assert_eq!(bundle_root(Path::new("/usr/local/bin/daisy")), None);
			assert_eq!(
				bundle_root(Path::new("/Applications/Daisy/Contents/MacOS/daisy-app")),
				None
			);
			assert_eq!(
				bundle_root(Path::new("/Applications/Daisy.app/Contents/MacOS")),
				None
			);
		}

		#[test]
		fn sibling_is_hidden_next_to_bundle() {
			assert_eq!(
				sibling(Path::new("/Applications/Daisy.app"), "new"),
				PathBuf::from("/Applications/.Daisy.app.new")
			);
		}

		#[test]
		fn plist_version_reads_short_version() {
			let plist = "<dict>\n<key>CFBundleName</key>\n<string>Daisy</string>\n\
				<key>CFBundleShortVersionString</key>\n<string>0.4.0</string>\n</dict>";
			assert_eq!(plist_version(plist).as_deref(), Some("0.4.0"));
			assert_eq!(plist_version("<dict></dict>"), None);
		}
	}
}

#[cfg(target_os = "windows")]
mod install {
	//! Windows：解 zip → 改名旧 exe → 拷新文件 → 拉起新进程（带等待标记）。

	use super::Release;
	use std::fs;
	use std::path::Path;
	use std::process::Command;

	/// 替换安装并拉起新进程。
	pub fn apply(_release: &Release, archive: &Path) -> Result<(), String> {
		let exe =
			std::env::current_exe().map_err(|error| format!("找不到当前可执行文件：{error}"))?;
		let dir = exe
			.parent()
			.ok_or_else(|| "找不到程序所在目录".to_string())?
			.to_path_buf();

		let stage = super::update_dir().join("stage");
		let _ = fs::remove_dir_all(&stage);
		super::extract_zip(archive, &stage)?;
		if !stage.join("daisy.exe").is_file() {
			let _ = fs::remove_dir_all(&stage);
			return Err("更新包里没有 daisy.exe".to_string());
		}

		// 运行中的 exe 不能覆盖，但同卷改名是允许的
		let old = dir.join("daisy.exe.old");
		let _ = fs::remove_file(&old);
		fs::rename(&exe, &old).map_err(|error| {
			let _ = fs::remove_dir_all(&stage);
			format!(
				"无法移走旧版本（{error}）。请把 Daisy 放在可写的目录（不要放在 Program Files 下）再更新"
			)
		})?;

		// 把暂存目录里的文件都搬到程序目录
		let copied = (|| -> Result<(), String> {
			let entries =
				fs::read_dir(&stage).map_err(|error| format!("读暂存目录失败：{error}"))?;
			for entry in entries.flatten() {
				let from = entry.path();
				if !from.is_file() {
					continue;
				}
				let Some(name) = from.file_name() else {
					continue;
				};
				fs::copy(&from, dir.join(name))
					.map_err(|error| format!("覆盖 {} 失败：{error}", from.display()))?;
			}
			Ok(())
		})();
		let _ = fs::remove_dir_all(&stage);
		if let Err(error) = copied {
			// 回滚：把旧 exe 放回去，至少还能开
			let _ = fs::copy(&old, &exe);
			return Err(error);
		}
		// 旧 exe 还占着句柄删不掉是正常的，下次启动由 cleanup_previous 清
		let _ = fs::remove_file(&old);

		// 拉起新进程并让它等旧进程退出（见 `wait_for_previous`），
		// 避免两个实例同时开加密库
		Command::new(&exe)
			.env("DAISY_WAIT_FOR_PID", std::process::id().to_string())
			.spawn()
			.map_err(|error| format!("启动新版本失败：{error}"))?;
		Ok(())
	}
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod install {
	use super::Release;
	use std::path::Path;

	/// 其它平台没有自动安装。
	pub fn apply(_release: &Release, _archive: &Path) -> Result<(), String> {
		Err("当前平台不支持自动安装更新".to_string())
	}
}

// ==================== 启动时的清理 / 等待 ====================

/// 清掉上次自更新留下的旧可执行文件（Windows 的 `daisy.exe.old`）。
///
/// 换文件时旧 exe 仍被运行中的进程占着，只能改名不能删；新版本起来时
/// 它已经空出来了，顺手清掉。其它平台无事可做。
pub fn cleanup_previous() {
	#[cfg(target_os = "windows")]
	if let Ok(exe) = std::env::current_exe()
		&& let Some(dir) = exe.parent()
	{
		let old = dir.join("daisy.exe.old");
		if old.exists() {
			let _ = fs::remove_file(&old);
		}
	}
}

/// 等指定进程退出（最多 15 秒）。
///
/// 自动更新后新进程带着 `DAISY_WAIT_FOR_PID=<旧 pid>` 启动，在开库之前
/// 先等旧进程彻底退掉。拿不到进程句柄（已经退了）就直接返回。
#[cfg(target_os = "windows")]
pub fn wait_for_previous(pid: u32) {
	use windows_sys::Win32::Foundation::CloseHandle;
	use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
	use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
	// SAFETY: 只查退出等待权限；句柄立即关闭；pid 来自环境变量，查不到返回空句柄。
	unsafe {
		let handle = OpenProcess(SYNCHRONIZE, 0, pid);
		if !handle.is_null() {
			WaitForSingleObject(handle, 15_000);
			CloseHandle(handle);
		}
	}
}

/// 读取 `DAISY_WAIT_FOR_PID` 并等待那个进程退出（Windows 自动更新用）。
pub fn wait_for_previous_from_env() {
	#[cfg(target_os = "windows")]
	if let Ok(raw) = std::env::var("DAISY_WAIT_FOR_PID")
		&& let Ok(pid) = raw.trim().parse::<u32>()
	{
		// SAFETY: 单线程启动早期调用
		unsafe { std::env::remove_var("DAISY_WAIT_FOR_PID") };
		wait_for_previous(pid);
	}
}

// ==================== 单元测试 ====================

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	#[test]
	fn parses_plain_and_decorated_versions() {
		assert!(Version::parse("0.4.0").is_some());
		assert_eq!(Version::parse("v1.2.3"), Version::parse("1.2.3"));
		assert_eq!(Version::parse("0.4.0-rc1"), Version::parse("0.4.0"));
		assert_eq!(Version::parse("0.4.0+build7"), Version::parse("0.4.0"));
		assert_eq!(Version::parse("0.4"), None);
		assert_eq!(Version::parse("0.4.0.1"), None);
		assert_eq!(Version::parse("abc"), None);
		assert_eq!(Version::parse(""), None);
	}

	/// 数值比较而不是字符串比较：0.10 比 0.9 新。
	#[test]
	fn compares_versions_numerically() {
		let newer = |candidate: &str, current: &str| {
			Version::parse(candidate).unwrap().is_newer_than(current)
		};
		assert!(newer("0.4.1", "0.4.0"));
		assert!(newer("0.10.0", "0.9.9"));
		assert!(newer("1.0.0", "0.9.9"));
		assert!(!newer("0.4.0", "0.4.0"));
		assert!(!newer("0.3.99", "0.4.0"));
		// 当前版本号解析不了时不该报「有新版本」
		assert!(!newer("9.9.9", "not-a-version"));
	}

	/// 资产按平台后缀挑，别的平台的不碰。
	fn sample_release_json() -> Value {
		json!({
			"tag_name": "0.5.0",
			"name": "Release-0.5.0",
			"draft": false,
			"prerelease": false,
			"body": "  - 新增自动更新  \n",
			"assets": [
				{ "name": "Daisy-0.5.0-windows-x64.zip", "browser_download_url": "https://example.com/win.zip", "size": 123, "digest": "sha256:AAAA" },
				{ "name": "Daisy-0.5.0-windows-arm64.zip", "browser_download_url": "https://example.com/win-arm64.zip", "size": 234, "digest": "sha256:cccc" },
				{ "name": "Daisy-0.5.0-release.dmg", "browser_download_url": "https://example.com/mac.dmg", "size": 456, "digest": "sha256:bbbb" }
			]
		})
	}

	#[test]
	fn picks_the_platform_asset_with_digest() {
		let release = parse_release(&sample_release_json()).expect("应当解析成功");
		assert_eq!(release.version, "0.5.0");
		assert_eq!(release.notes, "- 新增自动更新");
		match current_platform() {
			Some(Platform::MacOs) => {
				assert_eq!(release.asset.name, "Daisy-0.5.0-release.dmg");
				assert_eq!(release.asset.size, 456);
				assert_eq!(release.asset.sha256.as_deref(), Some("bbbb"));
			},
			Some(Platform::WindowsX64) => {
				assert_eq!(release.asset.name, "Daisy-0.5.0-windows-x64.zip");
				assert_eq!(release.asset.size, 123);
				assert_eq!(release.asset.sha256.as_deref(), Some("aaaa"));
			},
			Some(Platform::WindowsArm64) => {
				assert_eq!(release.asset.name, "Daisy-0.5.0-windows-arm64.zip");
				assert_eq!(release.asset.size, 234);
				assert_eq!(release.asset.sha256.as_deref(), Some("cccc"));
			},
			None => {},
		}
	}

	/// 每个平台只认自己那个包：Windows on ARM 不能被 x64 的包顶替。
	#[test]
	fn each_platform_picks_its_own_archive() {
		let json = sample_release_json();
		let mac = parse_release_for(&json, Some(Platform::MacOs)).expect("macOS 应有包");
		assert_eq!(mac.asset.name, "Daisy-0.5.0-release.dmg");
		let x64 = parse_release_for(&json, Some(Platform::WindowsX64)).expect("Windows x64 应有包");
		assert_eq!(x64.asset.name, "Daisy-0.5.0-windows-x64.zip");
		let arm64 =
			parse_release_for(&json, Some(Platform::WindowsArm64)).expect("Windows ARM64 应有包");
		assert_eq!(arm64.asset.name, "Daisy-0.5.0-windows-arm64.zip");
	}

	/// 只有 x64 的包时，ARM64 机器要报错说明缺哪个包，而不是默默拿 x64 的凑合。
	#[test]
	fn arm64_without_arm64_asset_reports_what_is_missing() {
		let mut json = sample_release_json();
		json["assets"] = json!([
			{ "name": "Daisy-0.5.0-windows-x64.zip", "browser_download_url": "https://example.com/win.zip", "size": 123 }
		]);
		let error = parse_release_for(&json, Some(Platform::WindowsArm64)).unwrap_err();
		assert!(
			error.contains("windows-arm64.zip"),
			"报错要说明缺哪种包：{error}"
		);
	}

	#[test]
	fn rejects_draft_and_prerelease() {
		let mut draft = sample_release_json();
		draft["draft"] = json!(true);
		assert!(parse_release(&draft).unwrap_err().contains("草稿"));

		let mut pre = sample_release_json();
		pre["prerelease"] = json!(true);
		assert!(parse_release(&pre).unwrap_err().contains("预发布"));
	}

	#[test]
	fn rejects_release_without_platform_asset() {
		let mut json = sample_release_json();
		json["assets"] = json!([{ "name": "Daisy-0.5.0-linux.tar.gz", "browser_download_url": "https://example.com/x" }]);
		assert!(parse_release(&json).is_err());
		// 有资产但没有 digest：解析允许（缺校验值时下载会拒绝）
		let mut no_digest = sample_release_json();
		// 按名字找 dmg 那个资产，别写死下标——资产列表顺序会变
		let dmg_index = no_digest["assets"]
			.as_array()
			.unwrap()
			.iter()
			.position(|asset| {
				asset["name"]
					.as_str()
					.is_some_and(|name| name.ends_with(".dmg"))
			})
			.expect("样例里应有 dmg 资产");
		no_digest["assets"][dmg_index]
			.as_object_mut()
			.unwrap()
			.remove("digest");
		let release = parse_release_for(&no_digest, Some(Platform::MacOs)).expect("应当能解析");
		assert_eq!(release.asset.sha256, None);
	}

	#[test]
	fn progress_text_handles_known_and_unknown_total() {
		assert_eq!(progress_text(512, 1024), "50%");
		assert_eq!(progress_text(2000, 1024), "100%");
		assert_eq!(progress_text(1_500_000, 0), "1.5 MB");
	}

	#[test]
	fn cache_skips_auto_check_within_ttl() {
		let dir = tempfile::tempdir().unwrap();
		assert!(
			!cache_is_fresh(dir.path(), now_secs()),
			"没有缓存文件时不新鲜"
		);

		write_cache(dir.path(), "0.3.21");
		let now = now_secs();
		assert!(cache_is_fresh(dir.path(), now), "刚查过且在 TTL 内");

		// 过期
		assert!(
			!cache_is_fresh(dir.path(), now + CHECK_TTL.as_secs() + 1),
			"超过 TTL 应当重查"
		);
	}

	/// 缓存里写着「有比当前新的版本」时必须重查——否则拿不到资产地址。
	#[test]
	fn cache_with_newer_version_never_skips() {
		let dir = tempfile::tempdir().unwrap();
		write_cache(dir.path(), "99.0.0");
		assert!(!cache_is_fresh(dir.path(), now_secs()));
	}

	#[test]
	fn extract_zip_writes_flat_files_and_skips_traversal() {
		let dir = tempfile::tempdir().unwrap();
		let zip_path = dir.path().join("pkg.zip");
		{
			let file = fs::File::create(&zip_path).unwrap();
			let mut writer = zip::ZipWriter::new(file);
			let options = zip::write::SimpleFileOptions::default()
				.compression_method(zip::CompressionMethod::Stored);
			writer.start_file("daisy.exe", options).unwrap();
			writer.write_all(b"NEW").unwrap();
			writer.start_file("../escape.txt", options).unwrap();
			writer.write_all(b"BAD").unwrap();
			writer.finish().unwrap();
		}
		let out = dir.path().join("stage");
		extract_zip(&zip_path, &out).unwrap();
		assert_eq!(fs::read(out.join("daisy.exe")).unwrap(), b"NEW");
		assert!(
			!dir.path().join("escape.txt").exists(),
			"不应解到目标目录之外"
		);
	}
}
