//! SSH 隧道（本地端口转发）的界面侧状态。
//!
//! 真正的监听与转发在 [`daisy_ssh::LocalForward`]；这里负责给每条隧道一个
//! 稳定的编号、生成界面用的快照，以及跟随 SSH 标签页的清理。
//!
//! 隧道归属于创建它的 SSH 标签页：
//! - 切到别的标签页不影响隧道继续转发；
//! - 标签页关闭 / 断开、或 SSH 会话断开时停止所有隧道并释放本地端口。

use std::net::SocketAddr;
use std::sync::Arc;

use daisy_ssh::{LocalForward, LocalForwardSpec, SshSession};

/// 展示在状态栏与隧道弹窗里的一条隧道快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelInfo {
	/// 隧道编号（同一标签页内唯一）。
	pub id: u64,
	/// 本机监听地址（含实际端口）。
	pub local_addr: SocketAddr,
	/// 远端目标主机。
	pub remote_host: String,
	/// 远端目标端口。
	pub remote_port: u16,
	/// 当前活动连接数。
	pub connections: usize,
}

/// 状态栏里的隧道汇总文案，例如 `SSH 隧道 2 条（3 个连接）`。
///
/// 多条隧道时状态栏只显示这一条汇总，避免逐个展开把底栏挤满；
/// 每条隧道的地址、连接数与停止操作都在隧道弹窗里。
#[must_use]
pub fn tunnel_summary(tunnel_count: usize, connections: usize) -> String {
	format!("SSH 隧道 {tunnel_count} 条（{connections} 个连接）")
}

/// 一个终端标签页上的 SSH 隧道集合。
#[derive(Default)]
pub struct SshTunnelSet {
	/// 按创建顺序保存；下标决定状态栏里的「隧道 N」编号。
	entries: Vec<TunnelEntry>,
	/// 下一条隧道的内部编号。
	next_id: u64,
}

struct TunnelEntry {
	/// 内部编号（停止按钮按它定位）。
	id: u64,
	/// 真正的转发句柄；drop 即停止监听并断开连接。
	forward: LocalForward,
}

impl SshTunnelSet {
	/// 新建一条隧道并登记。失败（规格不合法、本地端口占用等）不留下条目。
	pub fn start_on(
		&mut self,
		runtime: &tokio::runtime::Handle,
		session: Arc<SshSession>,
		spec: LocalForwardSpec,
	) -> Result<(), String> {
		let forward =
			LocalForward::start_on(runtime, session, spec).map_err(|error| error.to_string())?;
		let id = self.next_id;
		self.next_id = self.next_id.wrapping_add(1);
		self.entries.push(TunnelEntry { id, forward });
		Ok(())
	}

	/// 按内部编号停止并移除一条隧道。
	pub fn stop(&mut self, id: u64) {
		if let Some(position) = self.entries.iter().position(|entry| entry.id == id) {
			let entry = self.entries.remove(position);
			entry.forward.stop();
		}
	}

	/// 停止全部隧道并清空。
	pub fn stop_all(&mut self) {
		for entry in self.entries.drain(..) {
			entry.forward.stop();
		}
	}

	/// 清理已自行结束的隧道（例如会话断开导致接受循环退出）。
	pub fn prune_closed(&mut self) {
		self.entries.retain(|entry| !entry.forward.is_closed());
	}

	/// 生成给界面用的快照；已关闭的条目不显示。
	#[must_use]
	pub fn snapshot(&self) -> Vec<TunnelInfo> {
		self.entries
			.iter()
			.filter(|entry| !entry.forward.is_closed())
			.map(|entry| {
				let spec = entry.forward.spec();
				TunnelInfo {
					id: entry.id,
					local_addr: entry.forward.local_addr(),
					remote_host: spec.remote_host.clone(),
					remote_port: spec.remote_port,
					connections: entry.forward.connections(),
				}
			})
			.collect()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 状态栏只留一条汇总，格式固定。
	#[test]
	fn summary_matches_status_bar_wording() {
		assert_eq!(tunnel_summary(2, 3), "SSH 隧道 2 条（3 个连接）");
		assert_eq!(tunnel_summary(1, 0), "SSH 隧道 1 条（0 个连接）");
	}

	#[test]
	fn empty_set_has_empty_snapshot() {
		let set = SshTunnelSet::default();
		assert!(set.snapshot().is_empty());
	}
}
