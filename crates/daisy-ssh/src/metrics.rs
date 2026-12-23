//! SSH 会话的远端资源监控（CPU / 内存 / 物理网卡吞吐）。
//!
//! 通过既有 SSH 会话开一条独立的 exec 通道，周期性读取 Linux `/proc` 与
//! `/sys/class/net`，不申请 PTY、不经过登录 shell，也不会污染当前终端。
//! 非 Linux / 受限服务器上采集失败会自动退避并隐藏读数，不影响 SSH 会话本身。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::channel::RemoteShell;
use crate::session::SshSession;

/// 采样周期。
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
/// 非活动标签页的轮询间隔（只等激活，不执行远端命令）。
const IDLE_POLL: Duration = Duration::from_secs(1);
/// 单次采样等待超时。
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(3);
/// 连续失败时的最大退避时间。
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// 物理网卡判定：`/sys/class/net/<if>/device` 存在即认为有真实设备
/// （虚拟机里的 virtio / Hyper-V / vmxnet3 也有该链接）。
///
/// 同时读 `/proc/net/route` 与 `/proc/net/dev` 作为容器等无物理网卡环境下的兜底。
/// 脚本里不使用单引号，外层统一包 `/bin/sh -c '...'`。
const SAMPLE_SCRIPT: &str = r#"cat /proc/stat /proc/meminfo /proc/net/dev /proc/net/route 2>/dev/null; for d in /sys/class/net/*; do [ -e "$d/device" ] || continue; i=${d##*/}; rx=0; tx=0; read rx < "$d/statistics/rx_bytes" 2>/dev/null || continue; read tx < "$d/statistics/tx_bytes" 2>/dev/null || continue; echo "NIC $i $rx $tx"; done"#;

/// 单张网卡的实时速率。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceRate {
	/// 接口名（如 `eth0`）。
	pub name: String,
	/// 下行字节/秒。
	pub rx_bps: u64,
	/// 上行字节/秒。
	pub tx_bps: u64,
}

/// 一次完整采样得到的远端资源快照。
#[derive(Clone, Debug, PartialEq)]
pub struct SshMetrics {
	/// 全机 CPU 使用率（0~100）。
	pub cpu_percent: Option<f32>,
	/// 内存使用率（0~100）。
	pub mem_percent: Option<f32>,
	/// 已用内存（字节）。
	pub mem_used_bytes: Option<u64>,
	/// 总内存（字节）。
	pub mem_total_bytes: Option<u64>,
	/// 所有被统计网卡的下行合计（字节/秒）。
	pub rx_bps: Option<u64>,
	/// 所有被统计网卡的上行合计（字节/秒）。
	pub tx_bps: Option<u64>,
	/// 各网卡明细。
	pub interfaces: Vec<InterfaceRate>,
	/// `true` 表示只统计了物理网卡；`false` 表示走默认路由/唯一网卡兜底。
	pub physical_only: bool,
}

impl SshMetrics {
	/// CPU 读数文案。
	#[must_use]
	pub fn cpu_text(&self) -> String {
		let cpu = self
			.cpu_percent
			.map(|value| format!("{:.0}%", value.clamp(0.0, 100.0)))
			.unwrap_or_else(|| "—".to_string());
		format!("CPU {cpu}")
	}

	/// 内存读数文案。
	#[must_use]
	pub fn memory_text(&self) -> String {
		let mem = self
			.mem_percent
			.map(|value| format!("{:.0}%", value.clamp(0.0, 100.0)))
			.unwrap_or_else(|| "—".to_string());
		format!("内存 {mem}")
	}

	/// 网络读数文案。
	#[must_use]
	pub fn network_text(&self) -> String {
		let net = match (self.rx_bps, self.tx_bps) {
			(Some(rx), Some(tx)) => {
				format!("↓{} ↑{}", format_rate(rx), format_rate(tx))
			},
			_ => "—".to_string(),
		};
		format!("网络 {net}")
	}

	/// 底部状态栏用的一行摘要（纯文本）。
	#[must_use]
	pub fn summary_text(&self) -> String {
		format!(
			"{} · {} · {}",
			self.cpu_text(),
			self.memory_text(),
			self.network_text()
		)
	}

	/// 悬停提示：内存用量与逐网卡明细。
	#[must_use]
	pub fn detail_text(&self) -> String {
		let cpu = self
			.cpu_percent
			.map(|value| format!("{:.0}%", value.clamp(0.0, 100.0)))
			.unwrap_or_else(|| "—".to_string());
		let mut lines = vec![format!("CPU {cpu}")];
		let mem = self
			.mem_percent
			.map(|value| format!("{:.0}%", value.clamp(0.0, 100.0)))
			.unwrap_or_else(|| "—".to_string());
		let mem_detail = match (self.mem_used_bytes, self.mem_total_bytes) {
			(Some(used), Some(total)) => {
				format!("{mem}（{} / {}）", format_bytes(used), format_bytes(total))
			},
			_ => mem,
		};
		lines.push(format!("内存 {mem_detail}"));
		let net = match (self.rx_bps, self.tx_bps) {
			(Some(rx), Some(tx)) => {
				format!("↓{} ↑{}", format_rate(rx), format_rate(tx))
			},
			_ => "—".to_string(),
		};
		lines.push(format!("网络合计 {net}"));
		if !self.interfaces.is_empty() {
			lines.push(if self.physical_only {
				"物理网卡：".to_string()
			} else {
				"网卡（默认路由兜底）：".to_string()
			});
			for interface in &self.interfaces {
				lines.push(format!(
					"  {} ↓{} ↑{}",
					interface.name,
					format_rate(interface.rx_bps),
					format_rate(interface.tx_bps)
				));
			}
		} else if self.rx_bps.is_none() {
			lines.push("未识别到可统计的网卡".to_string());
		}
		lines.join("\n")
	}
}

fn format_rate(bytes_per_sec: u64) -> String {
	const KB: f64 = 1024.0;
	const MB: f64 = KB * 1024.0;
	const GB: f64 = MB * 1024.0;
	let value = bytes_per_sec as f64;
	if value < KB {
		format!("{bytes_per_sec} B/s")
	} else if value < MB {
		format!("{:.1} KB/s", value / KB)
	} else if value < GB {
		format!("{:.1} MB/s", value / MB)
	} else {
		format!("{:.1} GB/s", value / GB)
	}
}

fn format_bytes(bytes: u64) -> String {
	const KB: f64 = 1024.0;
	const MB: f64 = KB * 1024.0;
	const GB: f64 = MB * 1024.0;
	let value = bytes as f64;
	if value < KB {
		format!("{bytes} B")
	} else if value < MB {
		format!("{:.1} KB", value / KB)
	} else if value < GB {
		format!("{:.1} MB", value / MB)
	} else {
		format!("{:.1} GB", value / GB)
	}
}

/// 监控句柄：供界面读取最新快照，并控制活动/非活动采样。
pub struct MetricsWatch {
	shared: Arc<Shared>,
	abort: tokio::task::AbortHandle,
}

struct Shared {
	latest: Mutex<Option<SshMetrics>>,
	active: AtomicBool,
}

impl MetricsWatch {
	/// 最新一次完整快照；还没采完第一轮差分时为 `None`。
	#[must_use]
	pub fn latest(&self) -> Option<SshMetrics> {
		self.shared
			.latest
			.lock()
			.ok()
			.and_then(|guard| guard.clone())
	}

	/// 当前标签页是否处于活动状态；非活动时暂停远端采样。
	pub fn set_active(&self, active: bool) {
		self.shared.active.store(active, Ordering::Relaxed);
	}
}

impl Drop for MetricsWatch {
	fn drop(&mut self) {
		self.abort.abort();
	}
}

/// 在既有 SSH 会话上启动资源监控任务。
///
/// 必须在 tokio runtime 上下文中调用（连接建立任务里已经满足）。
pub fn spawn(session: Arc<SshSession>) -> MetricsWatch {
	let shared = Arc::new(Shared {
		latest: Mutex::new(None),
		active: AtomicBool::new(true),
	});
	let task_shared = Arc::clone(&shared);
	let handle = tokio::spawn(async move {
		run_monitor(session, task_shared).await;
	});
	MetricsWatch {
		shared,
		abort: handle.abort_handle(),
	}
}

async fn run_monitor(session: Arc<SshSession>, shared: Arc<Shared>) {
	let mut sampler = MetricsSampler::default();
	let mut failures: u32 = 0;
	let mut was_active = false;

	loop {
		if !shared.active.load(Ordering::Relaxed) {
			was_active = false;
			tokio::time::sleep(IDLE_POLL).await;
			continue;
		}
		if !was_active {
			was_active = true;
			// 切回该标签页时重置差分基准，避免把一大段空闲时间平均进当前读数。
			sampler.reset();
		}

		match sample_once(&session).await {
			Ok(output) => {
				failures = 0;
				if let Some(snapshot) = sampler.ingest(&output, Instant::now())
					&& let Ok(mut guard) = shared.latest.lock()
				{
					*guard = Some(snapshot);
				}
			},
			Err(error) => {
				failures = failures.saturating_add(1);
				tracing::debug!("SSH 资源监控采样失败：{error}");
				if failures >= 3
					&& let Ok(mut guard) = shared.latest.lock()
				{
					*guard = None;
				}
			},
		}

		let wait = if failures == 0 {
			SAMPLE_INTERVAL
		} else {
			backoff(failures)
		};
		tokio::time::sleep(wait).await;
	}
}

fn backoff(failures: u32) -> Duration {
	let shift = failures.min(4);
	let seconds = (2_u64 << shift).min(MAX_BACKOFF.as_secs());
	Duration::from_secs(seconds)
}

async fn sample_once(session: &SshSession) -> Result<String, String> {
	let command = format!("/bin/sh -c '{}'", SAMPLE_SCRIPT);
	let mut channel = RemoteShell::exec(session, &command)
		.await
		.map_err(|error| error.to_string())?;
	let (output, _code) = channel
		.collect(SAMPLE_TIMEOUT)
		.await
		.map_err(|error| error.to_string())?;
	Ok(String::from_utf8_lossy(&output).into_owned())
}

// ==================== /proc 解析 ====================

#[derive(Clone, Copy, Debug, Default)]
struct NetCounters {
	rx_bytes: u64,
	tx_bytes: u64,
}

#[derive(Debug, Default)]
struct RawSample {
	cpu_total: Option<u64>,
	cpu_idle: Option<u64>,
	mem_total_kb: Option<u64>,
	mem_available_kb: Option<u64>,
	/// `/proc/net/dev` 里的所有接口。
	all_net: BTreeMap<String, NetCounters>,
	/// sysfs 识别出的物理网卡及其计数器。
	physical: BTreeMap<String, NetCounters>,
	/// `/proc/net/route` 里的默认路由接口。
	default_iface: Option<String>,
}

impl RawSample {
	fn parse(text: &str) -> Self {
		let mut raw = Self::default();
		let mut mem_free_kb = None;
		let mut buffers_kb = None;
		let mut cached_kb = None;
		let mut route_metric: Option<u64> = None;

		for line in text.lines() {
			if let Some(rest) = line.strip_prefix("NIC ") {
				let mut parts = rest.split_whitespace();
				if let (Some(name), Some(rx), Some(tx)) = (parts.next(), parts.next(), parts.next())
					&& let (Ok(rx), Ok(tx)) = (rx.parse::<u64>(), tx.parse::<u64>())
				{
					raw.physical.insert(
						name.to_string(),
						NetCounters {
							rx_bytes: rx,
							tx_bytes: tx,
						},
					);
				}
				continue;
			}
			if let Some(rest) = line.strip_prefix("cpu ") {
				let values: Vec<u64> = rest
					.split_whitespace()
					.filter_map(|value| value.parse::<u64>().ok())
					.collect();
				if values.len() >= 4 {
					let total: u64 = values.iter().take(8).sum();
					let idle = values[3] + values.get(4).copied().unwrap_or(0);
					raw.cpu_total = Some(total);
					raw.cpu_idle = Some(idle);
				}
				continue;
			}
			if let Some(rest) = line.strip_prefix("MemTotal:") {
				raw.mem_total_kb = parse_kb(rest);
				continue;
			}
			if let Some(rest) = line.strip_prefix("MemAvailable:") {
				raw.mem_available_kb = parse_kb(rest);
				continue;
			}
			if let Some(rest) = line.strip_prefix("MemFree:") {
				mem_free_kb = parse_kb(rest);
				continue;
			}
			if let Some(rest) = line.strip_prefix("Buffers:") {
				buffers_kb = parse_kb(rest);
				continue;
			}
			if let Some(rest) = line.strip_prefix("Cached:") {
				cached_kb = parse_kb(rest);
				continue;
			}
			if line.starts_with("Iface") {
				continue;
			}
			// /proc/net/route：Iface Destination Gateway Flags RefCnt Use Metric Mask MTU ...
			if let Some(fields) = parse_route_line(line)
				&& fields.flags_up
				&& fields.destination == "00000000"
			{
				let better = route_metric.is_none_or(|metric| fields.metric < metric);
				if better {
					route_metric = Some(fields.metric);
					raw.default_iface = Some(fields.iface);
				}
				continue;
			}
			if let Some((name, counters)) = parse_net_dev_line(line) {
				raw.all_net.insert(name, counters);
			}
		}

		if raw.mem_available_kb.is_none() {
			raw.mem_available_kb = match (mem_free_kb, buffers_kb, cached_kb) {
				(Some(free), buffers, cached) => {
					Some(free + buffers.unwrap_or(0) + cached.unwrap_or(0))
				},
				_ => None,
			};
		}
		raw
	}
}

fn parse_kb(rest: &str) -> Option<u64> {
	rest.split_whitespace().next()?.parse().ok()
}

struct RouteLine {
	iface: String,
	destination: String,
	flags_up: bool,
	metric: u64,
}

fn parse_route_line(line: &str) -> Option<RouteLine> {
	let fields: Vec<&str> = line.split_whitespace().collect();
	if fields.len() < 8 || fields[0] == "Iface" {
		return None;
	}
	let flags = u64::from_str_radix(fields[3], 16).ok()?;
	let metric = fields[6].parse().ok()?;
	Some(RouteLine {
		iface: fields[0].to_string(),
		destination: fields[1].to_string(),
		flags_up: flags & 0x1 != 0,
		metric,
	})
}

fn parse_net_dev_line(line: &str) -> Option<(String, NetCounters)> {
	let (left, right) = line.split_once(':')?;
	let name = left.trim();
	if name.is_empty() || name.contains(char::is_whitespace) {
		return None;
	}
	let fields: Vec<u64> = right
		.split_whitespace()
		.filter_map(|value| value.parse::<u64>().ok())
		.collect();
	if fields.len() < 16 {
		return None;
	}
	Some((
		name.to_string(),
		NetCounters {
			rx_bytes: fields[0],
			tx_bytes: fields[8],
		},
	))
}

#[derive(Debug, Default)]
struct MetricsSampler {
	prev: Option<RawSample>,
	prev_at: Option<Instant>,
}

impl MetricsSampler {
	fn reset(&mut self) {
		self.prev = None;
		self.prev_at = None;
	}

	/// 喂入一次采样输出；第一次只建立基准返回 `None`，之后返回完整快照。
	fn ingest(&mut self, output: &str, now: Instant) -> Option<SshMetrics> {
		let raw = RawSample::parse(output);
		let elapsed = self
			.prev_at
			.map(|at| now.saturating_duration_since(at).as_secs_f64())
			.filter(|seconds| *seconds > 0.05);

		let previous = self.prev.take();
		let snapshot = previous.as_ref().map(|prev| {
			let cpu_percent = cpu_usage(prev, &raw);
			let (mem_percent, mem_used_bytes, mem_total_bytes) = memory_usage(&raw);

			let selected: Vec<(String, NetCounters, NetCounters)> = if !raw.physical.is_empty() {
				raw.physical
					.iter()
					.map(|(name, current)| {
						let before = prev.physical.get(name).copied().unwrap_or_default();
						(name.clone(), before, *current)
					})
					.collect()
			} else {
				let candidates: Vec<&str> = raw
					.all_net
					.keys()
					.filter(|name| name.as_str() != "lo")
					.map(String::as_str)
					.collect();
				let picked = raw
					.default_iface
					.as_deref()
					.filter(|name| raw.all_net.contains_key(*name))
					.or_else(|| (candidates.len() == 1).then(|| candidates[0]));
				match picked {
					Some(name) => vec![(
						name.to_string(),
						prev.all_net.get(name).copied().unwrap_or_default(),
						raw.all_net[name],
					)],
					None => Vec::new(),
				}
			};

			let physical_only = !raw.physical.is_empty();
			let mut interfaces = Vec::new();
			let mut total_rx: u64 = 0;
			let mut total_tx: u64 = 0;
			let mut have_net = false;
			if let Some(seconds) = elapsed {
				for (name, before, current) in selected {
					let rx = rate(before.rx_bytes, current.rx_bytes, seconds);
					let tx = rate(before.tx_bytes, current.tx_bytes, seconds);
					total_rx = total_rx.saturating_add(rx);
					total_tx = total_tx.saturating_add(tx);
					have_net = true;
					interfaces.push(InterfaceRate {
						name,
						rx_bps: rx,
						tx_bps: tx,
					});
				}
			}

			SshMetrics {
				cpu_percent,
				mem_percent,
				mem_used_bytes,
				mem_total_bytes,
				rx_bps: have_net.then_some(total_rx),
				tx_bps: have_net.then_some(total_tx),
				interfaces,
				physical_only,
			}
		});

		self.prev = Some(raw);
		self.prev_at = Some(now);
		snapshot
	}
}

fn rate(before: u64, current: u64, seconds: f64) -> u64 {
	if current < before || seconds <= 0.0 {
		return 0;
	}
	((current - before) as f64 / seconds).round() as u64
}

fn cpu_usage(prev: &RawSample, current: &RawSample) -> Option<f32> {
	let (prev_total, prev_idle) = (prev.cpu_total?, prev.cpu_idle?);
	let (cur_total, cur_idle) = (current.cpu_total?, current.cpu_idle?);
	let total_delta = cur_total.checked_sub(prev_total)?;
	if total_delta == 0 {
		return None;
	}
	let idle_delta = cur_idle.saturating_sub(prev_idle);
	let busy = total_delta.saturating_sub(idle_delta);
	Some((busy as f64 / total_delta as f64 * 100.0) as f32)
}

fn memory_usage(raw: &RawSample) -> (Option<f32>, Option<u64>, Option<u64>) {
	let (Some(total_kb), Some(available_kb)) = (raw.mem_total_kb, raw.mem_available_kb) else {
		return (None, None, None);
	};
	if total_kb == 0 {
		return (None, None, None);
	}
	let used_kb = total_kb.saturating_sub(available_kb);
	let percent = (used_kb as f64 / total_kb as f64 * 100.0) as f32;
	(
		Some(percent),
		Some(used_kb.saturating_mul(1024)),
		Some(total_kb.saturating_mul(1024)),
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sample_text(cpu_total: u64, cpu_idle: u64, eth_rx: u64, eth_tx: u64, extra: &str) -> String {
		format!(
			"cpu  {user} {nice} {system} {idle} 0 0 0 0 0 0\n\
			 MemTotal:        8388608 kB\n\
			 MemFree:         1048576 kB\n\
			 MemAvailable:    4194304 kB\n\
			 Buffers:           65536 kB\n\
			 Cached:          1048576 kB\n\
			 Inter-|   Receive                                                |  Transmit\n\
			  face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n\
			     lo: {lo_rx} 1 0 0 0 0 0 0 {lo_tx} 1 0 0 0 0 0 0\n\
			   eth0: {eth_rx} 1 0 0 0 0 0 0 {eth_tx} 1 0 0 0 0 0 0\n\
			 {extra}\
			 Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
			 eth0\t00000000\t01020304\t0003\t0\t0\t100\t00000000\t0\t0\t0\n",
			user = cpu_total.saturating_sub(cpu_idle),
			nice = 0,
			system = 0,
			idle = cpu_idle,
			lo_rx = 100,
			lo_tx = 100,
		)
	}

	#[test]
	fn cpu_memory_and_physical_network_rates() {
		let mut sampler = MetricsSampler::default();
		let t0 = Instant::now();
		let first = format!(
			"{}\
			 NIC eth0 1000 2000\n\
			 NIC eth1 500 600\n",
			sample_text(1000, 800, 1000, 2000, "")
		);
		assert!(sampler.ingest(&first, t0).is_none(), "第一帧只建立基准");

		let t1 = t0 + Duration::from_secs(2);
		let second = format!(
			"{}\
			 NIC eth0 3000 4000\n\
			 NIC eth1 900 1000\n",
			sample_text(1100, 850, 3000, 4000, "")
		);
		let snapshot = sampler.ingest(&second, t1).expect("第二帧应出快照");
		assert_eq!(snapshot.cpu_percent, Some(50.0));
		assert_eq!(snapshot.mem_percent, Some(50.0));
		assert_eq!(snapshot.mem_used_bytes, Some(4 * 1024 * 1024 * 1024));
		assert_eq!(snapshot.mem_total_bytes, Some(8 * 1024 * 1024 * 1024));
		// 只统计 sysfs 上报的物理网卡：eth0 + eth1，不含 lo
		assert!(snapshot.physical_only);
		assert_eq!(
			snapshot.interfaces,
			vec![
				InterfaceRate {
					name: "eth0".to_string(),
					rx_bps: 1000,
					tx_bps: 1000,
				},
				InterfaceRate {
					name: "eth1".to_string(),
					rx_bps: 200,
					tx_bps: 200,
				},
			]
		);
		assert_eq!(snapshot.rx_bps, Some(1200));
		assert_eq!(snapshot.tx_bps, Some(1200));
		assert!(snapshot.summary_text().contains("CPU 50%"));
		assert!(snapshot.summary_text().contains("内存 50%"));
		assert!(snapshot.detail_text().contains("物理网卡"));
	}

	#[test]
	fn falls_back_to_default_route_when_no_physical_nic() {
		let mut sampler = MetricsSampler::default();
		let t0 = Instant::now();
		let first = sample_text(100, 80, 1000, 2000, "");
		assert!(sampler.ingest(&first, t0).is_none());

		let t1 = t0 + Duration::from_secs(1);
		let second = sample_text(110, 88, 3000, 4000, "");
		let snapshot = sampler.ingest(&second, t1).expect("第二帧应出快照");
		assert!(!snapshot.physical_only);
		assert_eq!(snapshot.interfaces.len(), 1);
		assert_eq!(snapshot.interfaces[0].name, "eth0");
		assert_eq!(snapshot.interfaces[0].rx_bps, 2000);
		assert_eq!(snapshot.interfaces[0].tx_bps, 2000);
		assert!(snapshot.detail_text().contains("默认路由兜底"));
	}

	#[test]
	fn no_metric_when_multiple_virtual_nics_and_no_default_route() {
		let mut sampler = MetricsSampler::default();
		let t0 = Instant::now();
		let first = sample_text(100, 80, 1000, 2000, "")
			.replace("eth0\t00000000", "eth0\t00000001")
			.replace("lo: ", "veth0: ")
			.replace("eth0: ", "veth1: ");
		assert!(sampler.ingest(&first, t0).is_none());
		let second = sample_text(110, 88, 3000, 4000, "")
			.replace("eth0\t00000000", "eth0\t00000001")
			.replace("lo: ", "veth0: ")
			.replace("eth0: ", "veth1: ");
		let snapshot = sampler
			.ingest(&second, t0 + Duration::from_secs(1))
			.unwrap();
		assert!(snapshot.interfaces.is_empty());
		assert_eq!(snapshot.rx_bps, None);
	}

	#[test]
	fn rate_formatting_uses_readable_units() {
		assert_eq!(format_rate(512), "512 B/s");
		assert_eq!(format_rate(1536), "1.5 KB/s");
		assert_eq!(format_rate(3 * 1024 * 1024), "3.0 MB/s");
		assert_eq!(format_bytes(4 * 1024 * 1024 * 1024), "4.0 GB");
	}
}
