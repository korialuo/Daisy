//! RDP 代理桥接：本机监听 → 经代理拨号 → 目标主机。
//!
//! ## 为什么不用 FreeRDP 自带的代理
//!
//! FreeRDP 的 `proxy_prepare`（`libfreerdp/core/proxy.c`）对 `ProxyHostname`
//! 做 `winpr_str_is_valid_url` 校验，不通过就返回 FALSE——
//! 而 `transport.c` 拿到 FALSE 会**静默改拨目标主机直连**，没有任何报错。
//! Windows 构建没编 uriparser，`winpr_str_is_valid_url` 走 `PathIsURLA`，
//! 它要求带 scheme（`http://` 之类）：「127.0.0.1」这种裸主机名返回 FALSE
//! （微软文档示例：`PathIsURL("microsoft.com")` = FALSE）。
//! 结果就是**配了代理却从未走过代理**，代理软件退出后照样能连上——
//! 2026-12-29 Windows 真机核查的根因。
//!
//! ## 解决办法：daisy 自己做代理握手
//!
//! 复用 daisy-net 现成的 [`LocalForward`] + 代理拨号器（SOCKS5 / HTTP CONNECT，
//! 与 SSH 路径同一套实现，含认证与握手超时）：
//!
//! ```text
//!   FreeRDP ──TCP──▶ 127.0.0.1:port ──ProxyDialer──▶ 目标 host:port
//!                     （本模块起的 LocalForward）
//! ```
//!
//! FreeRDP 只连本机端口，永远不会触发它自己的代理逻辑；代理拨不通时
//! 入站连接被关掉，FreeRDP 握手失败 → 连接报错，**绝无直连回退**。
//! 失败细节（代理拒绝 / 超时 / 认证失败）从 [`ProxyRelay::last_error`] 取。

use std::sync::Arc;
use std::time::Duration;

use daisy_core::HostAddr;
use daisy_core::model::ProxyKind;
use daisy_net::{LocalForward, ProxyAuth, ProxyEndpoint, TargetAddr, build_dialer};

use crate::error::{RdpError, Result};
use crate::freerdp::{RdpProxy, RdpProxyKind};

/// 经代理拨号的连接/握手超时。
const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

/// 一条 RDP 会话的代理转发器。`Drop` 时释放本地监听端口。
pub(crate) struct ProxyRelay {
	/// 本地转发器（持后台 accept 循环）。`Drop` 时先于 runtime 释放。
	forward: Option<LocalForward>,
	/// 驱动转发任务的 tokio runtime。多线程：`spawn` 的任务要有
	/// worker 线程真正在跑，current-thread runtime 不 block_on 就不会
	/// 驱动任务。
	runtime: Option<tokio::runtime::Runtime>,
	/// 本地监听端口（交给 FreeRDP 去连的那个）。
	local_port: u16,
}

impl ProxyRelay {
	/// 为 `target_host:target_port` 经 `proxy` 的转发起本地监听器。
	///
	/// 监听器就绪后立刻返回，真正拨代理发生在 FreeRDP 入站连接时。
	pub fn start(target_host: &str, target_port: u16, proxy: RdpProxy) -> Result<Self> {
		let kind = match proxy.kind {
			RdpProxyKind::Socks5 => ProxyKind::Socks5,
			RdpProxyKind::Http => ProxyKind::Http,
		};
		let mut endpoint = ProxyEndpoint::new(kind, &proxy.host, proxy.port)
			.map_err(|error| RdpError::InvalidParams(format!("代理配置无效：{error}")))?;
		if let Some(username) = proxy.username.as_deref() {
			endpoint = endpoint.with_auth(ProxyAuth::new(
				username,
				proxy.password.as_deref().unwrap_or_default(),
			));
		}

		let dialer: Arc<dyn daisy_net::Dialer> =
			Arc::from(build_dialer(Some(endpoint), PROXY_CONNECT_TIMEOUT));

		let addr = HostAddr::parse(target_host)
			.map_err(|error| RdpError::InvalidParams(format!("目标地址不合法：{error}")))?;
		let target = TargetAddr::new(addr, target_port);

		let runtime = tokio::runtime::Builder::new_multi_thread()
			.worker_threads(2)
			.thread_name("daisy-rdp-proxy")
			.enable_all()
			.build()
			.map_err(|error| RdpError::InvalidParams(format!("启动代理转发线程失败：{error}")))?;
		let forward = runtime
			.block_on(LocalForward::bind("127.0.0.1:0", target, dialer))
			.map_err(|error| RdpError::InvalidParams(format!("启动代理转发失败：{error}")))?;
		let local_port = forward.local_port();
		let scheme = match proxy.kind {
			RdpProxyKind::Socks5 => "socks5",
			RdpProxyKind::Http => "http",
		};
		tracing::info!(
			"[代理] RDP 分流经 {scheme}://{}:{}：本机 127.0.0.1:{local_port} → 目标 {target_host}:{target_port}",
			proxy.host,
			proxy.port
		);
		Ok(Self {
			forward: Some(forward),
			runtime: Some(runtime),
			local_port,
		})
	}

	/// 本地监听端口。
	#[must_use]
	pub fn local_port(&self) -> u16 {
		self.local_port
	}

	/// 最近一次经代理拨号失败的原因（哪个环没通：代理拒绝 / 超时 / 认证）。
	#[must_use]
	pub fn last_error(&self) -> Option<String> {
		self.forward.as_ref().and_then(LocalForward::last_error)
	}
}

impl Drop for ProxyRelay {
	fn drop(&mut self) {
		// 先停转发（发停止信号，接受循环退出释放监听端口），再收 runtime
		self.forward.take();
		if let Some(runtime) = self.runtime.take() {
			// 活动连接可能还在 copy：给一点时间自然结束，不无限等
			runtime.shutdown_timeout(Duration::from_millis(200));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Read;

	/// 代理端口不可达时：本机转发连接被关闭（FreeRDP 握手失败）且错误原因
	/// 可读——绝不静默回退直连（这正是放弃 FreeRDP 内置代理的原因：
	/// Windows 上裸主机名校验失败会静默改拨目标主机）。
	#[test]
	fn unreachable_proxy_fails_and_reports_reason() {
		// 占一个端口再放掉：确保没人监听
		let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("占端口");
		let dead_port = listener.local_addr().expect("取端口").port();
		drop(listener);

		let proxy = RdpProxy {
			kind: RdpProxyKind::Socks5,
			host: "127.0.0.1".to_string(),
			port: dead_port,
			username: None,
			password: None,
		};
		let relay = ProxyRelay::start("192.0.2.1", 3389, proxy).expect("应能起本机监听");
		assert!(relay.local_port() > 0, "应拿到系统分配的端口");

		// FreeRDP 会做的就是连本机端口；代理死 → 连接被关闭 → 读到 EOF/错误
		let mut stream = std::net::TcpStream::connect(("127.0.0.1", relay.local_port()))
			.expect("连本机转发端口");
		let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
		let mut buf = [0u8; 8];
		let _ = stream.read(&mut buf);

		// 失败原因记在 relay 里（FreeRDP 侧只看到 EOF）
		let deadline = std::time::Instant::now() + Duration::from_secs(5);
		while relay.last_error().is_none() && std::time::Instant::now() < deadline {
			std::thread::sleep(Duration::from_millis(20));
		}
		let reason = relay.last_error().expect("代理不可达必须记录失败原因");
		assert!(!reason.is_empty(), "失败原因不能为空");
	}

	/// 目标地址不合法时直接报参数错误（在启动监听之前就失败）。
	#[test]
	fn invalid_target_is_rejected() {
		let proxy = RdpProxy {
			kind: RdpProxyKind::Http,
			host: "127.0.0.1".to_string(),
			port: 7890,
			username: None,
			password: None,
		};
		let error = ProxyRelay::start("", 3389, proxy)
			.err()
			.expect("空目标应被拒");
		assert!(matches!(error, RdpError::InvalidParams(_)), "应是参数错误");
	}
}
