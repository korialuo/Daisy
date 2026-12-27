//! SSH 本地端口转发（等价 `ssh -L`）。
//!
//! 在 `127.0.0.1:本地端口` 监听；每个本机 TCP 连接经当前 SSH 会话打开一条
//! `direct-tcpip` 通道，由远端 sshd 连接 `remote_host:remote_port`，双向转发字节。
//! 不新建 SSH 连接，远端也不需要额外组件。
//!
//! ```text
//!   本机程序 ──TCP──▶ 127.0.0.1:本地端口
//!                        │
//!                        └── direct-tcpip 通道（复用当前 SSH 会话）──▶ 远端 remote_host:remote_port
//! ```
//!
//! ## 监听范围
//!
//! **只绑回环地址 `127.0.0.1`**：隧道不该让同一局域网的其他机器借道访问远端内网。
//!
//! ## 生命周期
//!
//! [`LocalForward::start_on`] 同步完成端口绑定并返回——端口占用、无权限这类错误
//! 当场就能报给用户，不用再等异步结果。后台接受循环与每条连接各自起任务；
//! [`LocalForward::stop`]（以及 `Drop`）发停止信号并关闭监听器，活动连接随之断开。
//! SSH 会话断开时接受循环会自行结束并释放端口。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::{Result, SshError};
use crate::jump::SshChannelStream;
use crate::session::SshSession;

/// 本机监听地址：固定回环，避免被局域网其他机器借道。
pub const LOCAL_BIND_HOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// 打开远端转发通道的超时。
///
/// 远端不可达或会话半死时不能让本地连接无限挂着。
const CHANNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// 检查 SSH 会话是否已断开的间隔。
const SESSION_POLL_INTERVAL: Duration = Duration::from_millis(300);

/// 本地端口转发的规格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalForwardSpec {
	/// 本机监听端口；`0` 表示由系统分配一个空闲端口。
	pub local_port: u16,
	/// 远端目标主机（从 SSH 服务器视角解析并连接）。
	pub remote_host: String,
	/// 远端目标端口。
	pub remote_port: u16,
}

impl LocalForwardSpec {
	/// 构造规格。
	#[must_use]
	pub fn new(local_port: u16, remote_host: impl Into<String>, remote_port: u16) -> Self {
		Self {
			local_port,
			remote_host: remote_host.into(),
			remote_port,
		}
	}

	/// 校验并规范化：去掉远端地址首尾空白，拒绝空地址、空白/控制字符与 0 端口。
	fn normalized(&self) -> Result<Self> {
		let host = self.remote_host.trim();
		if host.is_empty() {
			return Err(SshError::Tunnel("远端地址不能为空".to_string()));
		}
		if host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
			return Err(SshError::Tunnel(
				"远端地址不能包含空白或控制字符".to_string(),
			));
		}
		if self.remote_port == 0 {
			return Err(SshError::Tunnel("远端端口需在 1-65535 之间".to_string()));
		}
		Ok(Self {
			local_port: self.local_port,
			remote_host: host.to_string(),
			remote_port: self.remote_port,
		})
	}
}

/// 一条正在运行的 SSH 本地端口转发。
pub struct LocalForward {
	/// 规范化后的规格。
	spec: LocalForwardSpec,
	/// 实际监听地址（当 `local_port == 0` 时是系统分配的端口）。
	local_addr: SocketAddr,
	/// 当前活动的本地转发连接数。
	connections: Arc<AtomicUsize>,
	/// 是否已停止（用户停止或 SSH 会话断开）。
	closed: Arc<AtomicBool>,
	/// 停止信号：`true` 通知接受循环与所有连接任务退出。
	stop_tx: watch::Sender<bool>,
	/// 接受循环任务；停止时直接 abort，保证监听端口尽快释放。
	accept_task: JoinHandle<()>,
}

impl LocalForward {
	/// 在指定 tokio runtime 上启动本地转发。
	///
	/// 绑定本地端口是同步的：端口被占用、无权限等错误直接从这里返回。
	/// 调用方传 `runtime` 而不是依赖当前上下文——界面线程不在 runtime 里。
	///
	/// # Errors
	///
	/// 规格不合法（远端地址为空等）、本地端口被占用/无权限，或 runtime 无法注册监听器。
	pub fn start_on(
		runtime: &tokio::runtime::Handle,
		session: Arc<SshSession>,
		spec: LocalForwardSpec,
	) -> Result<Self> {
		let spec = spec.normalized()?;

		let listener =
			std::net::TcpListener::bind(SocketAddr::new(LOCAL_BIND_HOST, spec.local_port))
				.map_err(|error| bind_error(spec.local_port, &error))?;
		listener
			.set_nonblocking(true)
			.map_err(|error| SshError::Tunnel(format!("设置本地监听端口为非阻塞失败：{error}")))?;
		let local_addr = listener
			.local_addr()
			.map_err(|error| SshError::Tunnel(format!("读取本地监听地址失败：{error}")))?;

		// `from_std` 必须在 runtime 上下文里做（要挂到它的 IO driver 上）。
		let listener = {
			let _guard = runtime.enter();
			TcpListener::from_std(listener)
				.map_err(|error| SshError::Tunnel(format!("初始化本地监听失败：{error}")))?
		};

		let connections = Arc::new(AtomicUsize::new(0));
		let closed = Arc::new(AtomicBool::new(false));
		let (stop_tx, stop_rx) = watch::channel(false);

		let accept_task = runtime.spawn(accept_loop(
			listener,
			Arc::clone(&session),
			spec.clone(),
			Arc::clone(&connections),
			Arc::clone(&closed),
			stop_tx.clone(),
			stop_rx,
		));

		tracing::info!(
			"SSH 隧道已启动：{} → {}:{}",
			local_addr,
			spec.remote_host,
			spec.remote_port
		);

		Ok(Self {
			spec,
			local_addr,
			connections,
			closed,
			stop_tx,
			accept_task,
		})
	}

	/// 实际监听地址（含系统分配的端口）。
	#[must_use]
	pub fn local_addr(&self) -> SocketAddr {
		self.local_addr
	}

	/// 规格（远端地址已规范化）。
	#[must_use]
	pub fn spec(&self) -> &LocalForwardSpec {
		&self.spec
	}

	/// 当前活动连接数。
	#[must_use]
	pub fn connections(&self) -> usize {
		self.connections.load(Ordering::Acquire)
	}

	/// 是否已停止（主动停止或 SSH 会话断开）。
	#[must_use]
	pub fn is_closed(&self) -> bool {
		self.closed.load(Ordering::Acquire)
	}

	/// 停止监听并断开所有活动连接；重复调用无副作用。
	pub fn stop(&self) {
		let _ = self.stop_tx.send(true);
		self.accept_task.abort();
		self.closed.store(true, Ordering::Release);
	}
}

impl Drop for LocalForward {
	fn drop(&mut self) {
		self.stop();
	}
}

impl std::fmt::Debug for LocalForward {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("LocalForward")
			.field("local_addr", &self.local_addr)
			.field("spec", &self.spec)
			.field("connections", &self.connections())
			.field("closed", &self.is_closed())
			.finish()
	}
}

/// 把绑定失败翻译成用户能直接照着处理的原因。
fn bind_error(port: u16, error: &std::io::Error) -> SshError {
	use std::io::ErrorKind;
	let reason = match error.kind() {
		ErrorKind::AddrInUse => format!("本机端口 {port} 已被占用"),
		ErrorKind::PermissionDenied => {
			format!("没有权限监听本机端口 {port}（1024 以下端口通常需要管理员权限）")
		},
		_ => format!("无法监听本机端口 {port}：{error}"),
	};
	SshError::Tunnel(reason)
}

/// 接受本机连接的主循环。
#[allow(clippy::too_many_arguments)]
async fn accept_loop(
	listener: TcpListener,
	session: Arc<SshSession>,
	spec: LocalForwardSpec,
	connections: Arc<AtomicUsize>,
	closed: Arc<AtomicBool>,
	stop_tx: watch::Sender<bool>,
	mut stop_rx: watch::Receiver<bool>,
) {
	let mut health = tokio::time::interval(SESSION_POLL_INTERVAL);
	health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
	// 第一次 tick 立刻到期；先吃掉，之后才是真正的周期检查。
	health.tick().await;

	loop {
		tokio::select! {
			biased;
			changed = stop_rx.changed() => {
				if changed.is_err() || *stop_rx.borrow() {
					break;
				}
			},
			_ = health.tick() => {
				if session.is_closed() {
					tracing::info!(
						"SSH 隧道停止监听：SSH 会话已断开（{} → {}:{}）",
						listener.local_addr().map(|addr| addr.to_string()).unwrap_or_else(|_| "?".to_string()),
						spec.remote_host,
						spec.remote_port
					);
					break;
				}
			},
			accepted = listener.accept() => {
				match accepted {
					Ok((stream, peer)) => {
						let conn_session = Arc::clone(&session);
						let conn_spec = spec.clone();
						let conn_connections = Arc::clone(&connections);
						let conn_stop_rx = stop_rx.clone();
						tokio::spawn(async move {
							serve_connection(
								stream,
								peer,
								conn_session,
								conn_spec,
								conn_connections,
								conn_stop_rx,
							)
							.await;
						});
					},
					Err(error) => {
						tracing::debug!("SSH 隧道 accept 失败：{error}");
						// 避免瞬时错误把 CPU 打满，同时保留对停止信号的响应
						tokio::select! {
							changed = stop_rx.changed() => {
								if changed.is_err() || *stop_rx.borrow() {
									break;
								}
							},
							_ = tokio::time::sleep(Duration::from_millis(100)) => {},
						}
					},
				}
			},
		}
	}

	closed.store(true, Ordering::Release);
	// 通知进行中的连接任务退出
	let _ = stop_tx.send(true);
}

/// 处理一条本机连接：开 direct-tcpip 通道并双向拷贝。
async fn serve_connection(
	mut local: TcpStream,
	peer: SocketAddr,
	session: Arc<SshSession>,
	spec: LocalForwardSpec,
	connections: Arc<AtomicUsize>,
	mut stop_rx: watch::Receiver<bool>,
) {
	let _counted = ConnectionCount::enter(connections);
	let _ = local.set_nodelay(true);
	if *stop_rx.borrow() {
		return;
	}

	let open = session.handle().channel_open_direct_tcpip(
		spec.remote_host.clone(),
		u32::from(spec.remote_port),
		peer.ip().to_string(),
		u32::from(peer.port()),
	);

	let channel = tokio::select! {
		biased;
		_ = wait_stopped(&mut stop_rx) => return,
		result = tokio::time::timeout(CHANNEL_OPEN_TIMEOUT, open) => result,
	};
	let channel = match channel {
		Ok(Ok(channel)) => channel,
		Ok(Err(error)) => {
			tracing::warn!(
				"SSH 隧道转发到 {}:{} 失败：{error}（远端可能禁止端口转发 AllowTcpForwarding）",
				spec.remote_host,
				spec.remote_port
			);
			return;
		},
		Err(_) => {
			tracing::warn!(
				"SSH 隧道转发到 {}:{} 超时（{} 秒）",
				spec.remote_host,
				spec.remote_port,
				CHANNEL_OPEN_TIMEOUT.as_secs()
			);
			return;
		},
	};

	let mut remote = SshChannelStream::new(channel.into_stream());
	tokio::select! {
		biased;
		_ = wait_stopped(&mut stop_rx) => {},
		result = tokio::io::copy_bidirectional(&mut local, &mut remote) => {
			if let Err(error) = result {
				tracing::debug!("SSH 隧道连接结束：{error}");
			}
		},
	}
}

/// 等到停止信号为 `true`（发送端关闭也算停止）。
async fn wait_stopped(stop_rx: &mut watch::Receiver<bool>) {
	loop {
		if *stop_rx.borrow() {
			return;
		}
		if stop_rx.changed().await.is_err() {
			return;
		}
	}
}

/// 活动连接计数守卫：构造时 +1，drop 时 -1。
struct ConnectionCount(Arc<AtomicUsize>);

impl ConnectionCount {
	fn enter(counter: Arc<AtomicUsize>) -> Self {
		counter.fetch_add(1, Ordering::AcqRel);
		Self(counter)
	}
}

impl Drop for ConnectionCount {
	fn drop(&mut self) {
		self.0.fetch_sub(1, Ordering::AcqRel);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::time::Duration;

	use tokio::io::{AsyncReadExt, AsyncWriteExt};
	use zeroize::Zeroizing;

	use crate::session::{AuthSpec, SshParams, SshTarget, connect};
	use crate::test_server::{PASSWORD, TestServerOptions, start};

	async fn test_session(server_port: u16) -> Arc<SshSession> {
		let params = SshParams::new(
			SshTarget::new("127.0.0.1", server_port, "daisy"),
			AuthSpec::Password {
				password: Zeroizing::new(PASSWORD.to_string()),
			},
		);
		Arc::new(connect(params).await.expect("测试 SSH 会话应能建立"))
	}

	/// 回显服务：把收到的字节原样写回。
	async fn echo_server() -> (u16, tokio::task::JoinHandle<()>) {
		let listener = TcpListener::bind("127.0.0.1:0")
			.await
			.expect("绑定回显端口失败");
		let port = listener.local_addr().expect("取地址失败").port();
		let handle = tokio::spawn(async move {
			while let Ok((mut socket, _)) = listener.accept().await {
				tokio::spawn(async move {
					let mut buf = vec![0u8; 4096];
					loop {
						match socket.read(&mut buf).await {
							Ok(0) | Err(_) => break,
							Ok(n) => {
								if socket.write_all(&buf[..n]).await.is_err() {
									break;
								}
							},
						}
					}
				});
			}
		});
		(port, handle)
	}

	async fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
		let deadline = tokio::time::Instant::now() + timeout;
		loop {
			if cond() {
				return true;
			}
			if tokio::time::Instant::now() >= deadline {
				return false;
			}
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	}

	#[test]
	fn rejects_invalid_specs_and_trims_host() {
		assert!(LocalForwardSpec::new(0, "  ", 3306).normalized().is_err());
		assert!(
			LocalForwardSpec::new(0, "127.0.0.1", 0)
				.normalized()
				.is_err()
		);
		assert!(LocalForwardSpec::new(0, "a b", 3306).normalized().is_err());

		let ok = LocalForwardSpec::new(13306, " 127.0.0.1 ", 3306)
			.normalized()
			.expect("合法规格应通过");
		assert_eq!(ok.remote_host, "127.0.0.1");
		assert_eq!(ok.remote_port, 3306);
	}

	#[tokio::test]
	async fn forwards_local_connections_to_remote_target() {
		let (echo_port, echo_task) = echo_server().await;
		let server = start(TestServerOptions::accepting_both()).await;
		let session = test_session(server.port).await;
		let runtime = tokio::runtime::Handle::current();

		let forward = LocalForward::start_on(
			&runtime,
			Arc::clone(&session),
			LocalForwardSpec::new(0, "127.0.0.1", echo_port),
		)
		.expect("启动隧道失败");

		assert_eq!(forward.local_addr().ip().to_string(), "127.0.0.1");
		assert!(forward.local_addr().port() > 0, "应拿到系统分配的端口");
		assert_eq!(forward.connections(), 0);
		assert!(!forward.is_closed());

		// 本机连隧道端口 → 经 SSH direct-tcpip → 回显服务
		let mut client = TcpStream::connect(forward.local_addr())
			.await
			.expect("连接隧道端口失败");
		client
			.write_all(b"hello-tunnel")
			.await
			.expect("写入隧道失败");
		let mut buf = [0u8; 32];
		let n = tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf))
			.await
			.expect("读取隧道响应超时")
			.expect("读取隧道响应失败");
		assert_eq!(&buf[..n], b"hello-tunnel", "应原样回显");
		assert!(
			wait_until(|| forward.connections() == 1, Duration::from_secs(2)).await,
			"活动连接数应为 1"
		);

		let snapshot = server.snapshot();
		assert!(
			snapshot
				.direct_tcpip_requests
				.iter()
				.any(|(host, port)| host == "127.0.0.1" && *port == u32::from(echo_port)),
			"远端应收到 direct-tcpip 请求：{:?}",
			snapshot.direct_tcpip_requests
		);

		drop(client);
		assert!(
			wait_until(|| forward.connections() == 0, Duration::from_secs(2)).await,
			"连接断开后活动连接数应归零"
		);

		// 本地端口已被占用时，启动第二隧道要报可读错误
		let occupied_port = forward.local_addr().port();
		let error = LocalForward::start_on(
			&runtime,
			Arc::clone(&session),
			LocalForwardSpec::new(occupied_port, "127.0.0.1", echo_port),
		)
		.expect_err("占用端口应失败");
		assert!(
			error.to_string().contains("已被占用"),
			"错误应说明端口被占用：{error}"
		);

		// 停止后监听端口释放
		forward.stop();
		assert!(forward.is_closed(), "stop 后应立即标记为已关闭");
		assert!(
			wait_until(
				|| std::net::TcpListener::bind(("127.0.0.1", occupied_port)).is_ok(),
				Duration::from_secs(2)
			)
			.await,
			"停止后应释放本地端口"
		);

		echo_task.abort();
	}

	#[tokio::test]
	async fn closing_ssh_session_stops_tunnel() {
		let server = start(TestServerOptions::accepting_both()).await;
		let session = test_session(server.port).await;
		let forward = LocalForward::start_on(
			&tokio::runtime::Handle::current(),
			Arc::clone(&session),
			LocalForwardSpec::new(0, "127.0.0.1", 80),
		)
		.expect("启动隧道失败");
		let local_port = forward.local_addr().port();

		server.stop();
		assert!(
			wait_until(|| forward.is_closed(), Duration::from_secs(3)).await,
			"SSH 会话断开后隧道应自动停止"
		);
		assert!(
			wait_until(
				|| std::net::TcpListener::bind(("127.0.0.1", local_port)).is_ok(),
				Duration::from_secs(3)
			)
			.await,
			"隧道停止后应释放本地端口"
		);
	}
}
